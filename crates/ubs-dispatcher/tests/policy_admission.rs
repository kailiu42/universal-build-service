#![cfg(feature = "testing")]
#![allow(clippy::unwrap_used, reason = "assert fixture operations succeed")]

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use ubs_db::build::scheduling::list_target_jobs;
use ubs_db::testing::TestRedis;
use ubs_dispatcher::{
    reaper,
    testing::{
        FaultLiveness, WORKER_BEARER, free_resources, gateway, hello, lane_hooks, offer,
        set_provider, settings,
    },
};
use ubs_model::types::{
    DiskClass, ExecutionClass as ModelClass, ExecutionProvider, ExecutionProviderPolicy,
    PackageFormat, ResourcePolicy, WaitReason,
};
use ubs_proto::WORKER_PROTOCOL_REVISION;
use ubs_proto::execution::{Selection, encode_offer};
use ubs_proto::worker::v1::{ExecutionClass, Heartbeat, Ready, session_request::Message};

use common::{DEADLINE, Fixture, assign};

#[tokio::test]
async fn kata_job_waits_for_kata_and_clears_its_reason_when_claimed() {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let redis_client = redis.redis();
    let replica = fixture.replica(Some(redis_client.clone())).await;
    fixture
        .jobs
        .set_policy(&ResourcePolicy {
            execution_provider: Some(ExecutionProviderPolicy::K8sKata),
            ..ResourcePolicy::default()
        })
        .await
        .unwrap();
    let id = fixture.enqueue("requires-kata").await;
    let (mut container, _) = replica.connect(WORKER_BEARER, hello("container", 1)).await;
    container
        .send(Message::Heartbeat(Heartbeat::default()))
        .await
        .unwrap();
    timeout(DEADLINE, async {
        while redis_client.heartbeat("container").await.unwrap().is_none() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("container heartbeat");

    let leader = tokio::spawn(reaper::run(replica.gateway.clone()));
    let mut conn = fixture.db().pool().acquire().await.unwrap();
    timeout(DEADLINE, async {
        loop {
            let jobs = list_target_jobs(&mut conn, &fixture.jobs.target)
                .await
                .unwrap();
            if jobs
                .iter()
                .any(|job| job.job.id == id && job.wait_reason == Some(WaitReason::Isolation))
            {
                break;
            }
            assert!(jobs.iter().all(|job| job.job.attempt.get() == 0));
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("leader classifies the unmatched Kata job");

    // A claim scan can lock the row even when policy rejects the worker.
    // Offer credit only after maintenance has classified the unlocked row.
    let hooks = lane_hooks(&replica.gateway);
    container
        .send(Message::Ready(Ready {
            free_slots: 1,
            free: Some(free_resources(1)),
        }))
        .await
        .unwrap();
    timeout(DEADLINE, hooks.wait_for_batches(1))
        .await
        .expect("container completed a claim batch");
    assert_eq!(fixture.location(id).await.job.attempt.get(), 0);

    let mut profile = hello("kata-vm", 1);
    set_provider(
        &mut profile,
        ExecutionProvider::Kubernetes,
        ExecutionClass::Kata,
    );
    let (mut kata, welcome) = replica.connect(WORKER_BEARER, profile).await;
    assert_eq!(welcome.protocol_revision, WORKER_PROTOCOL_REVISION);
    let assignment = assign(&mut kata).await;
    assert_eq!(assignment.job_id, u64::try_from(id.get()).unwrap());
    let selection = Selection::from_wire(assignment.selection.as_ref().unwrap()).unwrap();
    assert_eq!(selection.provider, ExecutionProvider::Kubernetes);
    assert_eq!(selection.execution_class, ModelClass::Kata);
    assert_eq!(
        selection.execution_provider,
        ExecutionProviderPolicy::K8sKata
    );
    let jobs = list_target_jobs(&mut conn, &fixture.jobs.target)
        .await
        .unwrap();
    let job = jobs.iter().find(|job| job.job.id == id).unwrap();
    assert_eq!(job.worker_id.as_deref(), Some("kata-vm"));
    assert_eq!(job.wait_reason, None);
    assert!(
        timeout(Duration::from_millis(30), container.recv())
            .await
            .is_err()
    );

    drop((conn, container, kata, replica));
    leader.await.unwrap();
    redis.close().await;
    fixture.close().await;
}

#[tokio::test]
async fn wait_diagnostics_respect_the_disk_class_and_current_ready_budget() {
    const DISK_CLASS: u64 = 64 << 30;
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let cache = redis.redis();
    let replica = fixture.replica(Some(cache.clone())).await;
    let observer = fixture.replica(Some(cache.clone())).await;
    let id = fixture.enqueue("requires-fixed-disk").await;
    let mut profile = hello("fixed-disk", 1);
    set_provider(
        &mut profile,
        ExecutionProvider::Podman,
        ExecutionClass::Container,
    );
    let mut fixed_offer = offer("x86_64", PackageFormat::Rpm, false);
    fixed_offer.disk_classes = vec![DiskClass::Fixed { bytes: DISK_CLASS }];
    profile.offers = vec![encode_offer(&fixed_offer)];
    let (mut worker, _) = replica.connect(WORKER_BEARER, profile).await;
    let mut batch = lane_hooks(&replica.gateway).hold_next_batch();
    let mut free = free_resources(1);
    free.disk_bytes = DISK_CLASS - 1;
    worker
        .send(Message::Ready(Ready {
            free_slots: 1,
            free: Some(free),
        }))
        .await
        .unwrap();
    worker
        .send(Message::Heartbeat(Heartbeat::default()))
        .await
        .unwrap();
    timeout(DEADLINE, async {
        while cache.heartbeat("fixed-disk").await.unwrap().is_none() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("fixed disk worker publishes its heartbeat");
    timeout(DEADLINE, batch.entered())
        .await
        .expect("worker reached the claim lane without locking the job");

    let leader = tokio::spawn(reaper::run(observer.gateway.clone()));
    let mut conn = fixture.db().pool().acquire().await.unwrap();
    timeout(DEADLINE, async {
        loop {
            let jobs = list_target_jobs(&mut conn, &fixture.jobs.target)
                .await
                .unwrap();
            if jobs
                .iter()
                .any(|job| job.job.id == id && job.wait_reason == Some(WaitReason::Capacity))
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the worker has the correct offer but cannot fund its disk class");

    batch.release();
    let assignment = assign(&mut worker).await;
    assert_eq!(assignment.job_id, u64::try_from(id.get()).unwrap());
    assert_eq!(
        assignment.grant.unwrap().charged.unwrap().disk_bytes,
        DISK_CLASS,
    );
    drop((conn, worker, replica, observer));
    leader.await.unwrap();
    redis.close().await;
    fixture.close().await;
}

#[tokio::test]
async fn reaper_classifies_wait_reasons_across_multiple_batches() {
    // Two full 256-job batches and one job in the final partial batch.
    const JOB_COUNT: usize = 2 * 256 + 1;
    let fixture = Fixture::start().await;
    let mut seeded = HashSet::with_capacity(JOB_COUNT);
    for index in 0..JOB_COUNT {
        seeded.insert(fixture.enqueue(&format!("no-worker-{index}")).await);
    }

    let shutdown = CancellationToken::new();
    let gateway = gateway(
        fixture.db().clone(),
        None,
        settings(),
        fixture.clock.clone(),
        Arc::new(FaultLiveness::new()),
        shutdown.clone(),
    )
    .await
    .expect("start dispatcher gateway without workers");
    let leader = tokio::spawn(reaper::run(gateway));

    let mut classified = 0;
    let result = timeout(DEADLINE, async {
        let mut conn = fixture.db().pool().acquire().await.unwrap();
        loop {
            classified = list_target_jobs(&mut conn, &fixture.jobs.target)
                .await
                .unwrap()
                .iter()
                .filter(|job| {
                    seeded.contains(&job.job.id) && job.wait_reason == Some(WaitReason::NoWorker)
                })
                .count();
            if classified == JOB_COUNT {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;

    shutdown.cancel();
    leader.await.unwrap();
    fixture.close().await;
    assert!(
        result.is_ok(),
        "only {classified} of {JOB_COUNT} seeded jobs had a NoWorker wait reason before the deadline"
    );
}
