#![cfg(feature = "testing")]

mod common;

use common::{DEADLINE, Fixture, assign, assigned, heartbeat, reply};
use tokio::time::timeout;
use ubs_db::build::jobs::BuildJobState;
use ubs_db::testing::expire_build_job_lease;
use ubs_dispatcher::testing::{
    FakeWorker, OTHER_WORKER_BEARER, WORKER_BEARER, free_resources, hello,
};
use ubs_model::types::{
    ExecutionClass, ExecutionProvider, ExecutionProviderPolicy, OfferedWorkload, PackageFormat,
};
use ubs_proto::WORKER_PROTOCOL_REVISION;
use ubs_proto::execution::Selection;
use ubs_proto::worker::v1::session_request::Message as Request;
use ubs_proto::worker::v1::session_response::Message as Reply;
use ubs_proto::worker::v1::{
    AssignJob, JobStarted, Ready, RejectJob, RejectReason, ResourceVector,
};

fn rejection(job: &AssignJob, reason: RejectReason) -> RejectJob {
    RejectJob {
        job_id: job.job_id,
        attempt: job.attempt,
        lease_id: job.lease_id,
        reason: reason.into(),
    }
}

async fn reject(worker: &FakeWorker, message: RejectJob) {
    worker
        .send(Request::RejectJob(message))
        .await
        .expect("send RejectJob");
}

async fn ready(worker: &FakeWorker, free_slots: u32) {
    worker
        .send(Request::Ready(Ready {
            free_slots,
            free: Some(free_resources(free_slots)),
        }))
        .await
        .expect("send Ready");
}

async fn start(worker: &FakeWorker, job: &AssignJob) {
    worker
        .send(Request::JobStarted(JobStarted {
            job_id: job.job_id,
            attempt: job.attempt,
            slot: 0,
        }))
        .await
        .expect("send JobStarted");
}

// A heartbeat renewal acknowledges all preceding reports on the worker stream.
async fn renew(fixture: &Fixture, worker: &mut FakeWorker, job: &AssignJob) {
    fixture.advance_to_renewal(job);
    worker
        .send(heartbeat(job))
        .await
        .expect("send renewal heartbeat");
    let Reply::LeaseRenewed(lease) = reply(worker).await else {
        panic!("expected the existing assignment to renew");
    };
    assert_eq!((lease.job_id, lease.lease_id), (job.job_id, job.lease_id));
}

#[tokio::test]
async fn incompatible_revisions_are_rejected_before_welcome() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    for revision in (0..WORKER_PROTOCOL_REVISION).chain([WORKER_PROTOCOL_REVISION + 1]) {
        let mut incompatible = hello("incompatible", 1);
        incompatible.protocol_revision = revision;
        let mut worker = FakeWorker::connect(&mut replica.rpc(), WORKER_BEARER, incompatible)
            .await
            .expect("open session to negotiate its revision");
        assert!(
            matches!(reply(&mut worker).await, Reply::UpgradeRequired(_)),
            "revision {revision} must not register a worker session"
        );
    }
    drop(replica);
    fixture.close().await;
}

#[tokio::test]
async fn a_shared_worker_credential_can_register_distinct_ids_and_pools() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let first = hello("first-worker", 1);
    let mut second = hello("second-worker", 1);
    second.pool = "another-pool".into();
    let ((first_session, first_welcome), (second_session, second_welcome)) = tokio::join!(
        replica.connect(WORKER_BEARER, first.clone()),
        replica.connect(WORKER_BEARER, second),
    );
    assert_ne!(first_welcome.session_id, second_welcome.session_id);

    let result = timeout(DEADLINE, async {
        let mut worker =
            FakeWorker::connect(&mut replica.rpc(), OTHER_WORKER_BEARER, first).await?;
        worker.recv().await
    })
    .await?
    .expect_err("another subject cannot reuse a registered worker ID");
    assert_eq!(result.code(), tonic::Code::PermissionDenied);

    drop((first_session, second_session, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn a_free_slot_without_resource_credit_cannot_claim() {
    let fixture = Fixture::start().await;
    let id = fixture.enqueue("container").await;
    let replica = fixture.replica(None).await;
    let (mut worker, welcome) = replica.connect(WORKER_BEARER, hello("container", 1)).await;
    assert_eq!(welcome.protocol_revision, WORKER_PROTOCOL_REVISION);

    for free in [None, Some(ResourceVector::default())] {
        worker
            .send(Request::Ready(Ready {
                free_slots: 1,
                free,
            }))
            .await
            .expect("send Ready with a free slot");
        assert!(
            timeout(std::time::Duration::from_millis(50), worker.recv())
                .await
                .is_err()
        );
        assert_eq!(fixture.location(id).await.job.attempt.get(), 0);
    }
    let job = assign(&mut worker).await;
    assert_eq!(job.job_name, "container");
    assert!(
        job.grant
            .as_ref()
            .is_some_and(|grant| grant.charged.is_some())
    );
    let selection = Selection::from_wire(job.selection.as_ref().expect("execution selection"))
        .expect("assign contains a valid execution selection");
    assert_eq!(selection.provider, ExecutionProvider::Kubernetes);
    assert_eq!(selection.execution_class, ExecutionClass::Container);
    assert_eq!(selection.execution_provider, ExecutionProviderPolicy::Auto);
    assert_eq!(
        selection.offer.workload,
        OfferedWorkload::Package {
            format: PackageFormat::Rpm,
        }
    );

    drop((worker, replica));
    fixture.close().await;
}

#[tokio::test]
async fn insufficient_resources_waits_for_fresh_credit_before_reclaiming() {
    let fixture = Fixture::start().await;
    fixture.enqueue("running").await;
    let id = fixture.enqueue("rejected").await;
    let fallback = fixture.enqueue("fallback").await;
    let replica = fixture.replica(None).await;
    let mut worker = replica.worker("concurrent", 3).await;
    ready(&worker, 2).await;
    let running = assigned(&mut worker).await;
    start(&worker, &running).await;
    ready(&worker, 2).await;
    let original = assigned(&mut worker).await;
    assert_eq!(original.job_name, "rejected");

    for _ in 0..2 {
        reject(
            &worker,
            rejection(&original, RejectReason::InsufficientResources),
        )
        .await;
    }
    renew(&fixture, &mut worker, &running).await;
    let released = fixture.location(id).await;
    assert_eq!(released.state, BuildJobState::Scheduled);
    assert_eq!(released.job.attempt.get(), original.attempt);
    assert_eq!(fixture.location(fallback).await.job.attempt.get(), 0);

    ready(&worker, 2).await;
    let retried = assigned(&mut worker).await;
    assert_eq!(retried.job_id, original.job_id);
    assert_eq!(retried.attempt, original.attempt + 1);

    reject(&worker, rejection(&original, RejectReason::InvalidGrant)).await;
    renew(&fixture, &mut worker, &retried).await;
    assert_eq!(fixture.location(id).await.state, BuildJobState::Dispatched);

    drop((worker, replica));
    fixture.close().await;
}

#[tokio::test]
async fn other_rejections_survive_ready_but_do_not_exclude_a_new_session() {
    let fixture = Fixture::start().await;
    let reasons = [
        ("over-capacity", i32::from(RejectReason::ExceedsCapacity)),
        ("bad-grant", i32::from(RejectReason::InvalidGrant)),
        ("unknown-reason", i32::MAX),
    ];
    for (name, _) in reasons {
        fixture.enqueue(name).await;
    }
    fixture.enqueue("fits").await;
    let replica = fixture.replica(None).await;
    let mut worker = replica.worker("rejecting", 1).await;

    for (name, reason) in reasons {
        let job = assign(&mut worker).await;
        assert_eq!(job.job_name, name);
        reject(
            &worker,
            RejectJob {
                reason,
                ..rejection(&job, RejectReason::Unspecified)
            },
        )
        .await;
    }
    assert_eq!(assign(&mut worker).await.job_name, "fits");

    let mut replacement = replica.worker("rejecting", 1).await;
    let retried = assign(&mut replacement).await;
    assert_eq!(retried.job_name, "over-capacity");
    assert_eq!(retried.attempt, 2);

    drop((worker, replacement, replica));
    fixture.close().await;
}

#[tokio::test]
async fn wrong_expired_and_started_leases_are_not_released() {
    let fixture = Fixture::start().await;
    let running_id = fixture.enqueue("running").await;
    let expired_id = fixture.enqueue("expired").await;
    let replica = fixture.replica(None).await;
    let mut worker = replica.worker("fenced", 2).await;
    ready(&worker, 2).await;
    let running = assigned(&mut worker).await;

    let report = || rejection(&running, RejectReason::InvalidGrant);
    for wrong in [
        RejectJob {
            job_id: running.job_id + 100,
            ..report()
        },
        RejectJob {
            attempt: running.attempt + 1,
            ..report()
        },
        RejectJob {
            lease_id: running.lease_id + 1,
            ..report()
        },
    ] {
        reject(&worker, wrong).await;
    }
    start(&worker, &running).await;
    ready(&worker, 1).await;
    let expired = assigned(&mut worker).await;
    assert_eq!(expired.job_name, "expired");
    assert!(
        expire_build_job_lease(fixture.db().pool(), expired_id)
            .await
            .expect("backdate the active lease")
    );
    reject(&worker, report()).await;
    reject(&worker, rejection(&expired, RejectReason::InvalidGrant)).await;
    renew(&fixture, &mut worker, &running).await;
    assert_eq!(
        fixture.location(running_id).await.state,
        BuildJobState::Building
    );
    assert_eq!(
        fixture.location(expired_id).await.state,
        BuildJobState::Dispatched
    );

    drop((worker, replica));
    fixture.close().await;
}
