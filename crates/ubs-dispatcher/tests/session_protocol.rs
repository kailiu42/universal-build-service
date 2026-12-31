#![cfg(feature = "testing")]

mod common;

use common::{DEADLINE, Fixture, assign, assigned, heartbeat, reply};
use tokio::time::timeout;
use ubs_db::build::jobs::BuildJobState;
use ubs_db::testing::expire_build_job_lease;
use ubs_dispatcher::testing::{
    FakeWorker, OTHER_WORKER_BEARER, WORKER_BEARER, hello, lane_hooks, offer, settings,
};
use ubs_model::types::{ExecutionClass, ExecutionProvider, OfferedWorkload, PackageFormat};
use ubs_proto::WORKER_PROTOCOL_REVISION;
use ubs_proto::execution::{Selection, offer_digest};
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
            free: None,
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
async fn a_worker_role_cannot_claim_an_unenrolled_identity_or_pool() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let enrolled = hello("enrolled", 1);
    let mut settings = settings();
    settings.workers.insert(
        enrolled.worker_id.clone(),
        serde_json::from_value(serde_json::json!({
            "subject": "fixture-primary-pool",
            "pool": enrolled.pool,
            "provider": "kubernetes",
            "execution_class": "container",
            "host_arch": "x86_64",
            "offer_digests": [hex::encode(offer_digest(&offer("x86_64", PackageFormat::Rpm, false)))],
        }))?,
    );
    let replica = fixture.replica_with(fixture.db().clone(), settings).await;
    for (bearer, rejected) in [
        (OTHER_WORKER_BEARER, enrolled.clone()),
        (WORKER_BEARER, hello("not-enrolled", 1)),
        (WORKER_BEARER, {
            let mut wrong_pool = enrolled.clone();
            wrong_pool.pool = "other".into();
            wrong_pool
        }),
    ] {
        let result = timeout(DEADLINE, async {
            let mut worker = FakeWorker::connect(&mut replica.rpc(), bearer, rejected).await?;
            worker.recv().await
        })
        .await?
        .expect_err("unauthorized registration must not receive Welcome");
        assert_eq!(result.code(), tonic::Code::PermissionDenied);
    }
    let id = fixture.enqueue("enrolled-only").await;
    let (mut worker, _) = replica.connect(WORKER_BEARER, enrolled).await;
    assert_eq!(assign(&mut worker).await.job_id, u64::try_from(id.get())?);

    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn sizing_off_dispatches_with_slots_even_if_free_vector_is_empty() {
    let fixture = Fixture::start().await;
    fixture.enqueue("container").await;
    let replica = fixture.replica(None).await;
    let (mut worker, welcome) = replica.connect(WORKER_BEARER, hello("container", 1)).await;
    assert_eq!(welcome.protocol_revision, WORKER_PROTOCOL_REVISION);

    worker
        .send(Request::Ready(Ready {
            free_slots: 1,
            free: Some(ResourceVector {
                cpu_millis: 1_000,
                memory_bytes: 0,
                disk_bytes: 0,
            }),
        }))
        .await
        .expect("send Ready with a free slot");
    let job = assigned(&mut worker).await;
    assert_eq!(job.job_name, "container");
    assert!(
        job.grant
            .as_ref()
            .is_some_and(|grant| grant.charged.is_some())
    );
    let selection = Selection::from_wire(job.selection.as_ref().expect("rev4 selection"))
        .expect("assign contains a valid execution selection");
    assert_eq!(selection.provider, ExecutionProvider::Kubernetes);
    assert_eq!(selection.execution_class, ExecutionClass::Container);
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
async fn insufficient_resources_blocks_in_flight_claims_until_next_ready() {
    let fixture = Fixture::start().await;
    fixture.enqueue("running").await;
    let id = fixture.enqueue("rejected").await;
    fixture.enqueue("fallback").await;
    let replica = fixture.replica(None).await;
    let mut worker = replica.worker("concurrent", 3).await;
    ready(&worker, 2).await;
    let running = assigned(&mut worker).await;
    let original = assigned(&mut worker).await;
    assert_eq!(original.job_name, "rejected");
    start(&worker, &running).await;

    let mut scan = lane_hooks(&replica.gateway).hold_next_batch();
    ready(&worker, 3).await;
    timeout(DEADLINE, scan.entered())
        .await
        .expect("claim request enters lane before rejection");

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

    scan.release();
    let fallback = assigned(&mut worker).await;
    assert_eq!(fallback.job_name, "fallback");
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
    let expired = assigned(&mut worker).await;
    assert_eq!(expired.job_name, "expired");
    assert!(
        expire_build_job_lease(fixture.db().pool(), expired_id)
            .await
            .expect("backdate the active lease")
    );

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
