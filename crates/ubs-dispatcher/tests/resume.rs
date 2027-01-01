#![cfg(feature = "testing")]

mod common;

use common::{DEADLINE, Fixture, assign, commit, failed_result, heartbeat, reply, resume};
use tokio::time::timeout;
use tonic::Code;
use ubs_db::build::jobs::{BuildJobRepository, PgBuildJobs};
use ubs_dispatcher::testing::{
    FakeWorker, OTHER_WORKER_BEARER, WORKER_BEARER, hello, offer, rpc_request,
};
use ubs_model::types::{JobId, PackageFormat};
use ubs_proto::execution::{RECOVERY_PROOF_BYTES, encode_offer};
use ubs_proto::worker::v1::session_response::Message;
use ubs_proto::worker::v1::{
    AssignJob, CancelMode, CommitResultRequest, CommitResultStatus, Hello, LeaseRenewed, ResumeJob,
};

async fn expect_discard(worker: &mut FakeWorker, original: &AssignJob) {
    let Message::CancelJob(rejected) = reply(worker).await else {
        panic!("the unbound attempt must be discarded");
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

async fn assert_lease_unchanged(fixture: &Fixture, job: JobId, original: &AssignJob) {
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
    assert_eq!(
        inputs.lease_id.map(|lease| lease.get()),
        Some(original.lease_id)
    );
}

fn reconnect_as(worker_id: &str, incarnation: Option<&str>, resume: ResumeJob) -> Hello {
    let mut greeting = hello(worker_id, 1);
    greeting.incarnation = incarnation.map(str::to_owned);
    greeting.resume.push(resume);
    greeting
}

async fn expect_handover(worker: &mut FakeWorker, previous: &ResumeJob) -> LeaseRenewed {
    let Message::LeaseRenewed(current) = reply(worker).await else {
        panic!("a matching recovery proof must recover the live assignment");
    };
    assert_eq!(
        (current.job_id, current.attempt, current.lease_id),
        (previous.job_id, previous.attempt, previous.lease_id + 1)
    );
    current
}

#[tokio::test]
async fn kube_proof_recovers_only_the_live_attempt_for_its_owner_and_profile() {
    const OWNER: &str = "kube-worker";
    const NEXT_PROCESS: Option<&str> = Some("replacement-process");
    const THIRD_PROCESS: Option<&str> = Some("third-process");

    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let id = fixture.enqueue("pod-recovery").await;
    let mut first = replica.worker(OWNER, 1).await;
    let original = assign(&mut first).await;
    drop(first);
    assert_eq!(original.recovery_proof.len(), RECOVERY_PROOF_BYTES);
    assert!(original.cache_ticket.is_empty());

    let valid = ResumeJob {
        recovery_proof: original.recovery_proof.clone(),
        ..resume(&original)
    };
    let mut wrong = valid.recovery_proof.clone();
    wrong[0] ^= 1;
    for recovery_proof in [Vec::new(), wrong, valid.recovery_proof[1..].to_vec()] {
        let request = ResumeJob {
            recovery_proof,
            ..valid.clone()
        };
        let (mut worker, _) = replica
            .connect(WORKER_BEARER, reconnect_as(OWNER, NEXT_PROCESS, request))
            .await;
        expect_discard(&mut worker, &original).await;
        assert_lease_unchanged(&fixture, id, &original).await;
    }
    let mut changed_selection = valid.clone();
    changed_selection.selection_digest[0] ^= 1;
    for greeting in [
        reconnect_as("another-worker", NEXT_PROCESS, valid.clone()),
        reconnect_as(OWNER, None, valid.clone()),
        reconnect_as(OWNER, NEXT_PROCESS, changed_selection),
    ] {
        let (mut worker, _) = replica.connect(WORKER_BEARER, greeting).await;
        expect_discard(&mut worker, &original).await;
        assert_lease_unchanged(&fixture, id, &original).await;
    }
    let wrong_subject = reconnect_as(OWNER, NEXT_PROCESS, valid.clone());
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

    let mut changed = reconnect_as(OWNER, NEXT_PROCESS, valid.clone());
    let mut changed_offer = offer(fixture.jobs.target.arch.as_str(), PackageFormat::Rpm, false);
    changed_offer.profile_digest = "b".repeat(64).parse().expect("valid alternate digest");
    changed.offers = vec![encode_offer(&changed_offer)];
    let (mut changed_profile, _) = replica.connect(WORKER_BEARER, changed).await;
    expect_discard(&mut changed_profile, &original).await;
    assert_lease_unchanged(&fixture, id, &original).await;
    drop(changed_profile);

    let (mut second, _) = replica
        .connect(
            WORKER_BEARER,
            reconnect_as(OWNER, NEXT_PROCESS, valid.clone()),
        )
        .await;
    let renewed = expect_handover(&mut second, &valid).await;
    assert!(renewed.cache_ticket.is_empty());
    drop(second);
    let current = AssignJob {
        lease_id: renewed.lease_id,
        lease_expires_at: renewed.lease_expires_at,
        capability_token: renewed.capability_token,
        ..original
    };

    // A valid proof for the attempt cannot substitute for its current lease.
    let (mut stale, _) = replica
        .connect(
            WORKER_BEARER,
            reconnect_as(OWNER, THIRD_PROCESS, valid.clone()),
        )
        .await;
    expect_discard(&mut stale, &current).await;
    assert_lease_unchanged(&fixture, id, &current).await;
    drop(stale);

    let current_request = ResumeJob {
        lease_id: current.lease_id,
        ..valid
    };
    let (mut third, _) = replica
        .connect(
            WORKER_BEARER,
            reconnect_as(OWNER, THIRD_PROCESS, current_request.clone()),
        )
        .await;
    let renewed = expect_handover(&mut third, &current_request).await;
    let final_assignment = AssignJob {
        lease_id: renewed.lease_id,
        lease_expires_at: renewed.lease_expires_at,
        capability_token: renewed.capability_token,
        ..current
    };
    assert_eq!(
        commit(&replica, &final_assignment)
            .await
            .expect("recovered lease can commit")
            .status,
        CommitResultStatus::Accepted as i32
    );

    drop((third, replica));
    fixture.close().await;
}

#[tokio::test]
async fn only_the_owner_can_resume_and_old_session_and_lease_are_fenced() {
    let fixture = Fixture::start().await;
    let a = fixture.replica(None).await;
    let b = fixture.replica(None).await;
    fixture.enqueue("recoverable").await;
    let (mut first, welcome) = a.connect(WORKER_BEARER, hello("original", 1)).await;
    let original = assign(&mut first).await;

    for (bearer, worker_id) in [
        (OTHER_WORKER_BEARER, "other-pool"),
        (WORKER_BEARER, "same-pool"),
    ] {
        let mut outsider_hello = hello(worker_id, 1);
        outsider_hello.resume.push(resume(&original));
        let (mut outsider, _) = a.connect(bearer, outsider_hello).await;
        expect_discard(&mut outsider, &original).await;
    }

    let mut returning = hello("original", 1);
    returning.resume.push(resume(&original));
    let (mut successor, replacement_welcome) = a.connect(WORKER_BEARER, returning).await;
    assert_ne!(welcome.session_id, replacement_welcome.session_id);
    let Message::LeaseRenewed(replacement) = reply(&mut successor).await else {
        panic!("the original worker must successfully resume the live assignment");
    };
    assert_eq!(replacement.job_id, original.job_id);
    assert_eq!(replacement.attempt, original.attempt);
    assert_eq!(
        replacement.lease_id,
        original.lease_id + 1,
        "outsider must not consume a lease"
    );
    assert!(
        replacement.capability_token != original.capability_token,
        "handover did not rotate token"
    );

    let old_stream = timeout(DEADLINE, first.recv())
        .await
        .expect("the replica closes the superseded stream");
    match old_stream {
        Ok(None) => {}
        Err(status) => assert_eq!(status.code(), Code::Unavailable),
        Ok(Some(_)) => panic!("superseded stream remained open"),
    }

    let stale = commit(&b, &original)
        .await
        .expect_err("previous generation cannot commit");
    assert_eq!(stale.code(), Code::FailedPrecondition);
    let request = rpc_request(
        CommitResultRequest {
            lease_id: replacement.lease_id,
            boot_failure: None,
            ..failed_result(&original)
        },
        WORKER_BEARER,
        Some(&replacement.capability_token),
    )
    .expect("valid replacement metadata");
    let committed = b
        .rpc()
        .commit_result(request)
        .await
        .expect("resumed attempt can commit");
    assert_eq!(
        committed.into_inner().status,
        CommitResultStatus::Accepted as i32
    );

    drop((successor, first, a, b));
    fixture.close().await;
}

#[tokio::test]
async fn a_different_replica_cannot_rotate_a_live_lease_without_its_binding() {
    let fixture = Fixture::start().await;
    let original_replica = fixture.replica(None).await;
    let other_replica = fixture.replica(None).await;
    let id = fixture.enqueue("unbound").await;
    let mut first = original_replica.worker("original", 1).await;
    let original = assign(&mut first).await;
    drop(first);

    let reconnect = reconnect_as(
        "original",
        Some("replacement-process"),
        ResumeJob {
            recovery_proof: original.recovery_proof.clone(),
            ..resume(&original)
        },
    );
    let (mut successor, _) = other_replica.connect(WORKER_BEARER, reconnect).await;
    expect_discard(&mut successor, &original).await;
    assert_lease_unchanged(&fixture, id, &original).await;

    drop((successor, original_replica, other_replica));
    fixture.close().await;
}

#[tokio::test]
async fn a_changed_offer_cannot_rotate_a_live_lease_on_the_original_replica() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let id = fixture.enqueue("offer-drift").await;
    let mut first = replica.worker("original", 1).await;
    let original = assign(&mut first).await;
    drop(first);

    let mut reconnect = hello("original", 1);
    // The same format and architecture are still offered, but by a different
    // certified profile. Re-running fresh admission alone would accept it.
    let mut changed = offer(fixture.jobs.target.arch.as_str(), PackageFormat::Rpm, false);
    changed.profile_digest = "b"
        .repeat(64)
        .parse()
        .expect("valid alternate profile digest");
    reconnect.offers = vec![encode_offer(&changed)];
    reconnect.resume.push(resume(&original));
    let (mut successor, _) = replica.connect(WORKER_BEARER, reconnect).await;
    expect_discard(&mut successor, &original).await;
    assert_lease_unchanged(&fixture, id, &original).await;

    drop((successor, replica));
    fixture.close().await;
}

#[tokio::test]
async fn altered_or_missing_selection_digests_cannot_rotate_a_live_lease() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let id = fixture.enqueue("digest-mismatch").await;
    let mut first = replica.worker("original", 1).await;
    let original = assign(&mut first).await;
    drop(first);

    let valid = resume(&original);
    let mut altered = valid.selection_digest.clone();
    altered[0] ^= 1;
    for selection_digest in [altered, Vec::new()] {
        let mut reconnect = hello("original", 1);
        reconnect.resume.push(ResumeJob {
            selection_digest,
            ..valid.clone()
        });
        let (mut successor, _) = replica.connect(WORKER_BEARER, reconnect).await;
        expect_discard(&mut successor, &original).await;
        assert_lease_unchanged(&fixture, id, &original).await;
    }

    drop(replica);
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
    assert_ne!(renewed.lease_id, current.lease_id);

    // A new assignment follows all resume replies, without relying on a silence timeout.
    fixture.enqueue("after-resume").await;
    let next = assign(&mut third).await;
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
