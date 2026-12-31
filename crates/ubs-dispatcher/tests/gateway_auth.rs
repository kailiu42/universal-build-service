#![cfg(feature = "testing")]

mod common;

use common::{DEADLINE, Fixture, assign, failed_result};
use tokio::time::timeout;
use tonic::Code;
use ubs_dispatcher::testing::{
    FakeWorker, OTHER_WORKER_BEARER, ROLELESS_BEARER, WORKER_BEARER, hello, rpc_request,
};
use ubs_proto::worker::v1::{BeginUploadRequest, ExecutionClass, SessionRequest};

#[tokio::test]
async fn authenticates_worker_sessions_and_authorizes_each_capability_use() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let mut client = replica.rpc();
    let missing = client
        .session(tokio_stream::iter(std::iter::empty::<SessionRequest>()))
        .await
        .expect_err("unauthenticated session must be rejected before Hello");
    assert_eq!(missing.code(), Code::Unauthenticated);
    for (bearer, code) in [
        ("invalid-worker", Code::Unauthenticated),
        (ROLELESS_BEARER, Code::PermissionDenied),
    ] {
        let error = FakeWorker::connect(&mut client, bearer, hello("rejected", 1))
            .await
            .expect_err("session authentication must reject this bearer");
        assert_eq!(error.code(), code);
    }

    fixture.enqueue("authorized").await;
    let mut worker = replica.worker("authorized", 1).await;
    let assignment = assign(&mut worker).await;
    let begin = || BeginUploadRequest {
        job_id: assignment.job_id,
        attempt: assignment.attempt,
    };
    let capability = assignment.capability_token.as_str();
    let request = rpc_request(begin(), WORKER_BEARER, Some(capability)).expect("valid metadata");
    client
        .begin_upload(request)
        .await
        .expect("worker can begin uploading its own job");

    for (body, bearer, token, expected) in [
        (begin(), WORKER_BEARER, None, Code::Unauthenticated),
        (
            begin(),
            WORKER_BEARER,
            Some("invalid-capability"),
            Code::Unauthenticated,
        ),
        (
            begin(),
            OTHER_WORKER_BEARER,
            Some(capability),
            Code::PermissionDenied,
        ),
        (
            BeginUploadRequest {
                job_id: assignment.job_id + 1,
                ..begin()
            },
            WORKER_BEARER,
            Some(capability),
            Code::PermissionDenied,
        ),
        (
            BeginUploadRequest {
                attempt: assignment.attempt + 1,
                ..begin()
            },
            WORKER_BEARER,
            Some(capability),
            Code::PermissionDenied,
        ),
    ] {
        let request = rpc_request(body, bearer, token).expect("well-formed request metadata");
        let rejection = client
            .begin_upload(request)
            .await
            .expect_err("unauthorized upload");
        assert_eq!(rejection.code(), expected);
    }

    for lease_id in [0, assignment.lease_id + 1] {
        let mut result = failed_result(&assignment);
        result.lease_id = lease_id;
        let request = rpc_request(result, WORKER_BEARER, Some(capability)).expect("valid metadata");
        let rejection = client
            .commit_result(request)
            .await
            .expect_err("mismatched commit lease");
        assert_eq!(rejection.code(), Code::FailedPrecondition);
    }

    drop((worker, client, replica));
    fixture.close().await;
}

#[tokio::test]
async fn authentication_does_not_authorize_an_inconsistent_execution_claim() {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let mut inconsistent = hello("inconsistent", 1);
    // Userns Kubernetes cannot turn itself into native KVM by declaring its class.
    inconsistent.execution_class = ExecutionClass::Kvm.into();
    let rejected = timeout(DEADLINE, async {
        let mut worker =
            FakeWorker::connect(&mut replica.rpc(), WORKER_BEARER, inconsistent).await?;
        worker.recv().await
    })
    .await
    .expect("gateway answers an invalid Hello promptly")
    .expect_err("invalid execution claims are rejected before Welcome");
    assert_eq!(rejected.code(), Code::InvalidArgument);

    drop(replica);
    fixture.close().await;
}
