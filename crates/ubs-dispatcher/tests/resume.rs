#![cfg(feature = "testing")]

mod common;

use common::{DEADLINE, Fixture, assign, assigned, commit, heartbeat, reply, resume};
use tokio::time::timeout;
use tonic::{Code, Status};
use ubs_db::build::jobs::{BuildJobRepository, PgBuildJobs};
use ubs_db::testing::expire_build_job_lease;
use ubs_dispatcher::testing::{FakeWorker, OTHER_WORKER_BEARER, WORKER_BEARER, hello, offer};
use ubs_model::types::{ExecutionProviderPolicy, JobId, PackageFormat, ResourcePolicy};
use ubs_proto::execution::encode_offer;
use ubs_proto::worker::v1::session_request::Message as Request;
use ubs_proto::worker::v1::session_response::Message;
use ubs_proto::worker::v1::{
    AssignJob, CancelMode, CommitResultStatus, LeaseRenewed, Ready, ResumeJob,
};

async fn expect_discard(worker: &mut FakeWorker, original: &AssignJob) {
    let Message::CancelJob(rejected) = reply(worker).await else {
        panic!("the rejected resume must discard the attempt on the worker");
    };
    assert_eq!(
        (rejected.job_id, rejected.attempt, rejected.mode),
        (
            original.job_id,
            original.attempt,
            CancelMode::Discard as i32
        )
    );
}

async fn durable_lease(fixture: &Fixture, job: JobId) -> u64 {
    let mut conn = fixture
        .db()
        .pool()
        .acquire()
        .await
        .expect("acquire DB connection");
    let inputs = PgBuildJobs
        .dispatch_inputs(&mut conn, job)
        .await
        .expect("read durable assignment")
        .expect("original job still exists");
    inputs.lease_id.expect("the job still has a lease").get()
}

async fn assert_lease_unchanged(fixture: &Fixture, job: JobId, original: &AssignJob) {
    assert_eq!(durable_lease(fixture, job).await, original.lease_id);
}

async fn expect_handover(worker: &mut FakeWorker, previous: &ResumeJob) -> LeaseRenewed {
    let Message::LeaseRenewed(current) = reply(worker).await else {
        panic!("the returning worker must recover the live assignment");
    };
    assert_eq!(
        (current.job_id, current.attempt),
        (previous.job_id, previous.attempt)
    );
    assert!(current.lease_id > previous.lease_id);
    current
}

#[tokio::test]
async fn only_the_authenticated_owner_can_resume_after_a_replica_exits() {
    const OWNER: &str = "original";
    let fixture = Fixture::start().await;
    let first_replica = fixture.replica(None).await;
    let id = fixture.enqueue("recoverable").await;
    let mut first = first_replica.worker(OWNER, 1).await;
    let original = assign(&mut first).await;
    drop((first, first_replica));

    let replica = fixture.replica(None).await;
    for (bearer, worker_id) in [
        (WORKER_BEARER, "same-account"),
        (OTHER_WORKER_BEARER, "other-account"),
    ] {
        let mut outsider = hello(worker_id, 1);
        outsider.resume.push(resume(&original));
        let (mut outsider, _) = replica.connect(bearer, outsider).await;
        expect_discard(&mut outsider, &original).await;
        assert_lease_unchanged(&fixture, id, &original).await;
    }
    let mut returning = hello(OWNER, 1);
    returning.incarnation = Some("replacement-process".into());
    returning.resume.push(resume(&original));
    let wrong_subject = returning.clone();
    let rejected = timeout(DEADLINE, async {
        let mut worker =
            FakeWorker::connect(&mut replica.rpc(), OTHER_WORKER_BEARER, wrong_subject).await?;
        worker.recv().await
    })
    .await
    .expect("reject wrong subject promptly")
    .expect_err("the same worker ID cannot be used by a different subject");
    assert_eq!(rejected.code(), Code::PermissionDenied);
    assert_lease_unchanged(&fixture, id, &original).await;

    let (mut successor, _) = replica.connect(WORKER_BEARER, returning).await;
    let renewed = expect_handover(&mut successor, &resume(&original)).await;
    assert_ne!(renewed.capability_token, original.capability_token);
    let stale = commit(&replica, &original)
        .await
        .expect_err("the original lease cannot commit after handover");
    assert_eq!(stale.code(), Code::FailedPrecondition);
    let current = AssignJob {
        lease_id: renewed.lease_id,
        lease_expires_at: renewed.lease_expires_at,
        capability_token: renewed.capability_token,
        ..original
    };
    assert_lease_unchanged(&fixture, id, &current).await;
    assert_eq!(
        commit(&replica, &current)
            .await
            .expect("recovered lease can commit")
            .status,
        CommitResultStatus::Accepted as i32
    );
    assert_eq!(
        commit(&replica, &current)
            .await
            .expect("the identical result can be retried")
            .status,
        CommitResultStatus::AlreadyCommitted as i32
    );
    drop((successor, replica));
    fixture.close().await;
}

#[tokio::test]
async fn concurrent_replicas_cannot_both_take_over_the_same_lease() {
    async fn resume_reply(worker: &mut FakeWorker) -> Result<Message, Status> {
        assert!(matches!(worker.recv().await?, Some(Message::Welcome(_))));
        Ok(worker
            .recv()
            .await?
            .expect("a resume reply or terminal status"))
    }

    let fixture = Fixture::start().await;
    let original_replica = fixture.replica(None).await;
    let id = fixture.enqueue("contended-lease").await;
    let mut worker = original_replica.worker("original", 1).await;
    let original = assign(&mut worker).await;
    drop((worker, original_replica));

    let left = fixture.replica(None).await;
    let right = fixture.replica(None).await;
    let mut returning = hello("original", 1);
    returning.resume.push(resume(&original));

    // Prevent either handover from rotating the lease before both RPCs have sent Hello.
    let mut lock = fixture.db().pool().begin().await.expect("lock transaction");
    sqlx::query("SELECT id FROM build_jobs WHERE id = $1 FOR UPDATE")
        .bind(id.get())
        .fetch_one(&mut *lock)
        .await
        .expect("lock the original job");
    let mut left_rpc = left.rpc();
    let mut right_rpc = right.rpc();
    let (mut a, mut b) = timeout(DEADLINE, async {
        let (a, b) = tokio::join!(
            FakeWorker::connect(&mut left_rpc, WORKER_BEARER, returning.clone()),
            FakeWorker::connect(&mut right_rpc, WORKER_BEARER, returning.clone()),
        );
        (a.expect("left session RPC"), b.expect("right session RPC"))
    })
    .await
    .expect("both contenders opened their sessions");
    lock.rollback().await.expect("release the original job");

    let (a_reply, b_reply) = timeout(DEADLINE, async {
        tokio::join!(resume_reply(&mut a), resume_reply(&mut b))
    })
    .await
    .expect("both contenders received a reply or were superseded");
    let mut winner = None;
    let mut superseded = false;
    for (response, other_replica) in [(a_reply, &right), (b_reply, &left)] {
        match response {
            Ok(Message::LeaseRenewed(renewed)) => {
                assert!(
                    winner.replace((renewed, other_replica)).is_none(),
                    "only one contender can renew the same original lease"
                );
            }
            Ok(Message::CancelJob(cancelled)) => {
                assert_eq!(cancelled.job_id, original.job_id);
                assert_eq!(cancelled.attempt, original.attempt);
                assert_eq!(cancelled.mode(), CancelMode::Discard);
            }
            Err(status) if status.code() == Code::Unavailable => {
                assert!(status.message().contains("superseded"), "{status}");
                superseded = true;
            }
            other => panic!("unexpected takeover reply: {other:?}"),
        }
    }
    drop((a, b));

    let lease_id = durable_lease(&fixture, id).await;
    assert!(lease_id > original.lease_id);
    assert_eq!(
        commit(&right, &original)
            .await
            .expect_err("the original capability is fenced")
            .code(),
        Code::FailedPrecondition
    );

    let (renewed, verifier) = if let Some((renewed, verifier)) = winner {
        assert_eq!(renewed.lease_id, lease_id);
        (renewed, verifier)
    } else {
        // A registration can supersede the winner after its transaction commits
        // but before the gateway delivers its renewal. Recover the durable lease.
        assert!(
            superseded,
            "a handover without a reply requires supersession"
        );
        let previous = ResumeJob {
            lease_id,
            ..resume(&original)
        };
        returning.resume = vec![previous];
        let (mut successor, _) = left.connect(WORKER_BEARER, returning).await;
        (expect_handover(&mut successor, &previous).await, &right)
    };
    assert_eq!(
        (renewed.job_id, renewed.attempt),
        (original.job_id, original.attempt)
    );
    assert_ne!(renewed.capability_token, original.capability_token);
    let current = AssignJob {
        lease_id: renewed.lease_id,
        lease_expires_at: renewed.lease_expires_at,
        capability_token: renewed.capability_token,
        ..original
    };
    assert_eq!(
        commit(verifier, &current)
            .await
            .expect("another replica accepts the durable lease's capability")
            .status,
        CommitResultStatus::Accepted as i32
    );

    drop((left, right));
    fixture.close().await;
}

#[tokio::test]
async fn resuming_on_the_same_replica_closes_the_superseded_stream() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    fixture.enqueue("recoverable").await;
    let (mut first, welcome) = replica.connect(WORKER_BEARER, hello("original", 1)).await;
    let original = assign(&mut first).await;

    let mut returning = hello("original", 1);
    returning.resume.push(resume(&original));
    let (mut successor, replacement_welcome) = replica.connect(WORKER_BEARER, returning).await;
    assert_ne!(welcome.session_id, replacement_welcome.session_id);
    expect_handover(&mut successor, &resume(&original)).await;

    let old_stream = timeout(DEADLINE, first.recv())
        .await
        .expect("the replica closes the superseded stream");
    match old_stream {
        Ok(None) => {}
        Err(status) => assert_eq!(status.code(), Code::Unavailable),
        Ok(Some(_)) => panic!("superseded stream remained open"),
    }

    drop((successor, first, replica));
    fixture.close().await;
}

#[tokio::test]
async fn a_replica_rejects_an_incompatible_offer_or_current_policy() {
    let fixture = Fixture::start().await;
    let first_replica = fixture.replica(None).await;
    let id = fixture.enqueue("offer-drift").await;
    let mut first = first_replica.worker("original", 1).await;
    let original = assign(&mut first).await;
    drop((first, first_replica));

    let replica = fixture.replica(None).await;
    let mut returning = hello("original", 1);
    returning.resume.push(resume(&original));
    let mut incompatible = returning.clone();
    incompatible.offers = vec![encode_offer(&offer(
        fixture.jobs.target.arch.as_str(),
        PackageFormat::Deb,
        false,
    ))];
    let (mut incompatible, _) = replica.connect(WORKER_BEARER, incompatible).await;
    expect_discard(&mut incompatible, &original).await;
    assert_lease_unchanged(&fixture, id, &original).await;

    fixture
        .jobs
        .set_policy(&ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::K8sKata),
            ..ResourcePolicy::default()
        })
        .await
        .expect("require Kata after assignment");
    let (mut rejected, _) = replica.connect(WORKER_BEARER, returning).await;
    expect_discard(&mut rejected, &original).await;
    assert_lease_unchanged(&fixture, id, &original).await;

    drop((rejected, incompatible, replica));
    fixture.close().await;
}

#[tokio::test]
async fn stale_and_expired_leases_cannot_be_rotated() {
    let fixture = Fixture::start().await;
    let first_replica = fixture.replica(None).await;
    let id = fixture.enqueue("lease-fence").await;
    let mut first = first_replica.worker("original", 1).await;
    let original = assign(&mut first).await;
    drop((first, first_replica));

    let replica = fixture.replica(None).await;
    let mut returning = hello("original", 1);
    returning.resume.push(resume(&original));
    let (mut successor, _) = replica.connect(WORKER_BEARER, returning.clone()).await;
    let renewed = expect_handover(&mut successor, &resume(&original)).await;
    let current = AssignJob {
        lease_id: renewed.lease_id,
        lease_expires_at: renewed.lease_expires_at,
        capability_token: renewed.capability_token,
        ..original
    };
    drop(successor);

    let (mut stale, _) = replica.connect(WORKER_BEARER, returning.clone()).await;
    expect_discard(&mut stale, &current).await;
    assert_lease_unchanged(&fixture, id, &current).await;
    drop(stale);

    assert!(
        expire_build_job_lease(fixture.db().pool(), id)
            .await
            .expect("backdate the current lease")
    );
    returning.resume = vec![resume(&current)];
    let (mut expired, _) = replica.connect(WORKER_BEARER, returning).await;
    expect_discard(&mut expired, &current).await;
    assert_lease_unchanged(&fixture, id, &current).await;

    drop((expired, replica));
    fixture.close().await;
}

#[tokio::test]
async fn duplicate_entries_resume_only_the_newest_lease_for_an_attempt() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    fixture.enqueue("recoverable").await;
    let mut first = replica.worker("original", 1).await;
    let original = assign(&mut first).await;
    drop(first);

    let mut reconnect = hello("original", 1);
    reconnect.resume.push(resume(&original));
    let (mut second, _) = replica.connect(WORKER_BEARER, reconnect).await;
    let Message::LeaseRenewed(current) = reply(&mut second).await else {
        panic!("the first reconnection must rotate the lease");
    };

    let mut reconnect = hello("original", 3);
    reconnect.resume.push(resume(&original));
    reconnect.resume.resize(
        3,
        ResumeJob {
            lease_id: current.lease_id,
            ..resume(&original)
        },
    );
    let (mut third, _) = replica.connect(WORKER_BEARER, reconnect).await;
    let Message::LeaseRenewed(renewed) = reply(&mut third).await else {
        panic!("the old generation must not produce a cancellation for the live attempt");
    };
    assert_eq!(
        (renewed.job_id, renewed.attempt),
        (original.job_id, original.attempt)
    );
    assert!(renewed.lease_id > current.lease_id);

    // Ready already accounts for the resumed job. Its remaining disk funds
    // exactly one equivalent grant; charging the resumed job again would block it.
    fixture.enqueue("after-resume").await;
    let free = original
        .grant
        .and_then(|grant| grant.charged)
        .expect("original assignment has a funded grant");
    third
        .send(Request::Ready(Ready {
            free_slots: 1,
            free: Some(free),
        }))
        .await
        .expect("send Ready with the remaining capacity");
    let next = assigned(&mut third).await;
    assert_ne!(next.job_id, original.job_id);

    drop((second, third, replica));
    fixture.close().await;
}

#[tokio::test]
async fn resume_entries_over_slots_are_rejected_without_rotating_the_lease() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let id = fixture.enqueue("recoverable").await;
    let mut first = replica.worker("original", 1).await;
    let original = assign(&mut first).await;

    let mut reconnect = hello("original", 1);
    reconnect.resume = vec![resume(&original), resume(&original)];
    let rejected = timeout(DEADLINE, async {
        let mut worker = FakeWorker::connect(&mut replica.rpc(), WORKER_BEARER, reconnect).await?;
        worker.recv().await
    })
    .await
    .expect("gateway rejects oversized resume promptly")
    .expect_err("an oversized resume must fail before Welcome");
    assert_eq!(rejected.code(), Code::InvalidArgument);

    assert_lease_unchanged(&fixture, id, &original).await;

    fixture.advance_to_renewal(&original);
    first
        .send(heartbeat(&original))
        .await
        .expect("send heartbeat");
    let Message::LeaseRenewed(renewed) = reply(&mut first).await else {
        panic!("rejecting a Hello must not supersede the original session");
    };
    assert_eq!(renewed.lease_id, original.lease_id);

    drop((first, replica));
    fixture.close().await;
}
