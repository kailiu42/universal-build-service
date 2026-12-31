#![cfg(feature = "testing")]

mod common;

use std::time::Duration;

use common::{
    DEADLINE, Fixture, Replica, assign, assigned, failed_result, heartbeat, reply, resume,
};
use serde_json::json;
use tokio::time::{sleep, timeout};
use tonic::{Code, Status};
use ubs_db::build::jobs::{BuildJobRepository, BuildJobState, CancelMode, JobLease, PgBuildJobs};
use ubs_db::build::{profiles, scheduling::list_target_jobs, sizing_pools, telemetry};
use ubs_db::testing::{TestRedis, expire_build_job_badhost};
use ubs_dispatcher::liveness::{Heartbeat, Liveness, RedisLiveness};
use ubs_dispatcher::testing::{
    FakeWorker, WORKER_BEARER, hello, lane_hooks, offer, rpc_request, set_provider, settings,
};
use ubs_model::types::{
    BuildOutcome, ExecutionProvider, FailureClass, IsolationPolicy, JobId, PackageFormat,
    ResourcePolicy, WaitReason,
};
use ubs_proto::execution::{Selection, encode_offer};
use ubs_proto::worker::v1::session_request::Message;
use ubs_proto::worker::v1::session_response;
use ubs_proto::worker::v1::{
    AssignJob, BootFailure, CancelMode as WireCancelMode, CommitResultRequest, CommitResultStatus,
    ExecutionClass, Hello, JobFinished, JobOutcome, LogSignal, Ready, ResourceTelemetry,
    ResourceVector, ResultFile,
};
use ubs_storage_client::v1::MAX_RESULT_FILES;

const GIB: u64 = 1 << 30;
const CAPACITY: ResourceVector = ResourceVector {
    cpu_millis: 16_000,
    memory_bytes: 64 * GIB,
    disk_bytes: 128 * GIB,
};

fn kvm(worker: &str) -> Hello {
    let mut profile = hello(worker, 1);
    set_provider(&mut profile, ExecutionProvider::Kvm, ExecutionClass::Kvm);
    profile.capacity = Some(CAPACITY);
    profile
}

async fn enqueue_boot(fixture: &Fixture, package: &str) -> anyhow::Result<JobId> {
    fixture.jobs.enqueue_boot_ranked(package, 4, 0.0).await
}

fn unpinned_deb_buildinfo(package: &str) -> String {
    format!(
        r#"<buildinfo project="Test" repository="standard" package="{package}">
<arch>x86_64</arch><srcmd5>aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</srcmd5>
<file>{package}.dsc</file><config>Type: dsc
Binarytype: deb
Repotype: debian
VMinstall: kernel-obs-build
</config><path project="Toolchain" repository="standard"/>
<bdep name="kernel-obs-build" vminstall="1" arch="amd64" repoarch="x86_64" version="1"
 project="Toolchain" repository="standard" package="kernel-obs-build"
 binary="kernel-obs-build_1_amd64.deb" hdrmd5="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"/>
</buildinfo>"#,
    )
}

#[tokio::test]
async fn deb_without_bootstrap_pin_is_not_offered_to_native_kvm() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    let id = fixture
        .jobs
        .enqueue_with_buildinfo(
            "unpinned-deb",
            false,
            &unpinned_deb_buildinfo("unpinned-deb"),
        )
        .await?;
    let mut profile = kvm("native-deb");
    profile.offers = vec![encode_offer(&offer("x86_64", PackageFormat::Deb, false))];
    let (mut worker, _) = replica.connect(WORKER_BEARER, profile).await;
    worker
        .send(Message::Heartbeat(
            ubs_proto::worker::v1::Heartbeat::default(),
        ))
        .await?;
    timeout(DEADLINE, async {
        while redis.redis().heartbeat("native-deb").await?.is_none() {
            sleep(Duration::from_millis(10)).await;
        }
        anyhow::Ok(())
    })
    .await??;

    let leader = tokio::spawn(ubs_dispatcher::reaper::run(replica.gateway.clone()));
    timeout(DEADLINE, async {
        let mut conn = fixture.db().pool().acquire().await?;
        loop {
            let jobs = list_target_jobs(&mut conn, &fixture.jobs.target).await?;
            if jobs
                .iter()
                .any(|job| job.job.id == id && job.wait_reason == Some(WaitReason::Capabilities))
            {
                return anyhow::Ok(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;

    let hooks = lane_hooks(&replica.gateway);
    let (_, batches) = hooks.batch_counts();
    worker
        .send(Message::Ready(Ready {
            free_slots: 1,
            free: None,
        }))
        .await?;
    timeout(DEADLINE, hooks.wait_for_batches(batches + 1)).await?;
    let location = fixture.location(id).await;
    assert_eq!(location.state, BuildJobState::Scheduled);
    assert_eq!(location.job.attempt.get(), 0);
    assert!(
        timeout(Duration::from_millis(30), worker.recv())
            .await
            .is_err()
    );

    drop((worker, replica));
    leader.await?;
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn deb_only_kvm_session_cannot_resume_an_rpm_attempt() -> anyhow::Result<()> {
    const WORKER: &str = "kvm-format-reconnect";
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    let id = enqueue_boot(&fixture, "rpm").await?;
    let mut profile = kvm(WORKER);
    let (mut first, _) = replica.connect(WORKER_BEARER, profile.clone()).await;
    let original = assign(&mut first).await;
    assert_eq!(original.job_id, id.get().cast_unsigned());
    let lease = JobLease::from_wire(original.job_id, original.attempt, original.lease_id)?;
    profile.offers = vec![encode_offer(&offer("x86_64", PackageFormat::Deb, false))];
    profile.resume.push(resume(&original));
    let (mut worker, _) = replica.connect(WORKER_BEARER, profile).await;
    let session_response::Message::CancelJob(cancel) = reply(&mut worker).await else {
        panic!("wrong-format worker must not take over the RPM attempt");
    };
    assert_eq!(
        (cancel.job_id, cancel.attempt),
        (original.job_id, original.attempt)
    );
    let location = fixture.location(id).await;
    assert_eq!(location.job, lease.job);
    let mut conn = fixture.db().pool().acquire().await?;
    let inputs = PgBuildJobs
        .dispatch_inputs(&mut conn, id)
        .await?
        .expect("RPM inputs");
    assert_eq!(inputs.lease_id, Some(lease.lease_id));

    drop((conn, first, worker, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

fn file(name: &str) -> ResultFile {
    ResultFile {
        name: name.into(),
        size: 0,
        sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
        md5: "d41d8cd98f00b204e9800998ecf8427e".into(),
    }
}

fn boot_request(job: &AssignJob, failure: BootFailure) -> CommitResultRequest {
    CommitResultRequest {
        files: vec![file("logfile")],
        boot_failure: Some(failure.into()),
        ..failed_result(job)
    }
}

async fn submit(
    replica: &Replica,
    job: &AssignJob,
    request: CommitResultRequest,
) -> Result<CommitResultStatus, Status> {
    let request = rpc_request(request, WORKER_BEARER, Some(&job.capability_token))
        .expect("valid fixture metadata");
    let response = timeout(DEADLINE, replica.rpc().commit_result(request))
        .await
        .expect("gateway answered the commit RPC")?;
    Ok(CommitResultStatus::try_from(response.into_inner().status)
        .expect("gateway returned a known commit status"))
}

async fn assert_failed(fixture: &Fixture, job: &AssignJob, names: &[&str]) -> anyhow::Result<()> {
    let lease = JobLease::from_wire(job.job_id, job.attempt, job.lease_id)?;
    let location = fixture.location(lease.job.id).await;
    assert_eq!(location.state, BuildJobState::Finished);
    assert_eq!(location.job, lease.job);
    assert_eq!(location.committed_lease_id, Some(lease.lease_id));

    let mut tx = fixture.db().pool().begin().await?;
    let results = PgBuildJobs
        .claim_imports(&mut tx, location.repo_shard_id, 2)
        .await?;
    let [result] = results.as_slice() else {
        panic!("expected exactly one result ready to import, got {results:?}");
    };
    assert_eq!(result.job, lease.job);
    assert_eq!(result.outcome, BuildOutcome::Failed);
    assert_eq!(
        result
            .manifest
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        names
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn invalid_project_boot_requests_leave_the_lease_unsettled() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    let id = enqueue_boot(&fixture, "invalid-boot").await?;
    let (mut worker, _) = replica.connect(WORKER_BEARER, kvm("invalid-boot")).await;
    let job = assign(&mut worker).await;
    let request = || boot_request(&job, BootFailure::Input);
    let rejected = [("explicit unspecified", 0), ("unknown failure", i32::MAX)]
        .into_iter()
        .map(|(case, boot_failure)| {
            (
                case,
                CommitResultRequest {
                    boot_failure: Some(boot_failure),
                    ..request()
                },
            )
        })
        .chain(
            [
                ("unknown outcome", i32::MAX),
                ("successful outcome", JobOutcome::Succeeded.into()),
                ("badhost outcome", JobOutcome::Badhost.into()),
            ]
            .into_iter()
            .map(|(case, outcome)| {
                (
                    case,
                    CommitResultRequest {
                        outcome,
                        ..request()
                    },
                )
            }),
        )
        .chain(
            [
                ("empty manifest", Vec::new()),
                ("missing logfile", vec![file("meta")]),
                ("package file", vec![file("logfile"), file("package.rpm")]),
                ("nested log", vec![file("logfile"), file("logs/logfile")]),
                ("duplicate logfile", vec![file("logfile"), file("logfile")]),
                (
                    "invalid digest",
                    vec![ResultFile {
                        sha256: "g".repeat(64),
                        ..file("logfile")
                    }],
                ),
                (
                    "too many files",
                    vec![file("logfile"); MAX_RESULT_FILES + 1],
                ),
            ]
            .into_iter()
            .map(|(case, files)| (case, CommitResultRequest { files, ..request() })),
        );
    for (case, request) in rejected {
        assert_eq!(
            submit(&replica, &job, request)
                .await
                .expect_err(case)
                .code(),
            Code::InvalidArgument,
            "{case}"
        );
    }
    let location = fixture.location(id).await;
    assert_eq!(location.state, BuildJobState::Dispatched);
    assert_eq!(location.committed_lease_id, None);
    assert_eq!(
        submit(&replica, &job, request()).await?,
        CommitResultStatus::Accepted
    );
    assert_failed(&fixture, &job, &["logfile"]).await?;

    drop((worker, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn ordinary_container_capability_cannot_report_project_boot() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    let id = fixture.enqueue("container-build").await;
    let mut worker = replica.worker("container", 1).await;
    let job = assign(&mut worker).await;
    assert_eq!(job.job_id, id.get().cast_unsigned());
    assert_eq!(
        submit(&replica, &job, boot_request(&job, BootFailure::Launch))
            .await
            .expect_err("a container capability does not authorize ProjectBoot")
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        submit(&replica, &job, failed_result(&job)).await?,
        CommitResultStatus::Accepted,
        "the same capability still authorizes a recipe failure"
    );
    assert_eq!(fixture.location(id).await.state, BuildJobState::Finished);

    drop((worker, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn project_boot_settles_before_build_start_without_telemetry() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    fixture
        .jobs
        .set_policy(&ResourcePolicy {
            isolation_policy: Some(IsolationPolicy::Kvm),
            ..ResourcePolicy::default()
        })
        .await?;
    let id = enqueue_boot(&fixture, "early-boot").await?;
    let mut kata = hello("kata", 1);
    set_provider(
        &mut kata,
        ExecutionProvider::Kubernetes,
        ExecutionClass::Kata,
    );
    let (kata, _) = replica.connect(WORKER_BEARER, kata).await;
    let hooks = lane_hooks(&replica.gateway);
    let (_, batches) = hooks.batch_counts();
    kata.send(Message::Ready(Ready {
        free_slots: 1,
        free: None,
    }))
    .await?;
    timeout(DEADLINE, hooks.wait_for_batches(batches + 1)).await?;
    assert_eq!(fixture.location(id).await.job.attempt.get(), 0);

    let (mut worker, _) = replica.connect(WORKER_BEARER, kvm("early-kvm")).await;
    let job = assign(&mut worker).await;
    assert_eq!(job.job_id, id.get().cast_unsigned());
    let selection = Selection::from_wire(job.selection.as_ref().expect("KVM selection"))?;
    assert_eq!(selection.provider, ExecutionProvider::Kvm);
    assert_eq!(selection.isolation, IsolationPolicy::Kvm);
    assert_eq!(fixture.location(id).await.state, BuildJobState::Dispatched);
    let request = CommitResultRequest {
        files: vec![file("logfile"), file("meta")],
        ..boot_request(&job, BootFailure::Input)
    };
    assert_eq!(
        submit(&replica, &job, request).await?,
        CommitResultStatus::Accepted
    );
    assert_failed(&fixture, &job, &["logfile", "meta"]).await?;

    drop((kata, worker, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

async fn ready(worker: &mut FakeWorker) -> anyhow::Result<AssignJob> {
    worker
        .send(Message::Ready(Ready {
            free_slots: 1,
            free: Some(CAPACITY),
        }))
        .await?;
    Ok(assigned(worker).await)
}

async fn record_heartbeat(
    live: &RedisLiveness,
    worker_id: &str,
    worker: &FakeWorker,
    job: &AssignJob,
) -> anyhow::Result<()> {
    let lease = JobLease::from_wire(job.job_id, job.attempt, job.lease_id)?;
    worker.send(heartbeat(job)).await?;
    timeout(DEADLINE, async {
        while !matches!(
            live.heartbeat(worker_id).await,
            Heartbeat::Present(document) if document.last_seen(lease).is_some()
        ) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

async fn finished(worker: &FakeWorker, job: &AssignJob) -> anyhow::Result<()> {
    worker
        .send(Message::JobFinished(JobFinished {
            job_id: job.job_id,
            attempt: job.attempt,
            outcome: JobOutcome::Failed.into(),
            committed: true,
        }))
        .await?;
    Ok(())
}

#[tokio::test]
async fn enforced_project_boot_ignores_oom_and_replays_across_replicas() -> anyhow::Result<()> {
    const BOOT: &str = "boot-oom";
    const RECIPE: &str = "recipe-oom";
    const WORKER: &str = "enforced-kvm";
    let fixture = Fixture::start().await;
    let (leader, epoch) = fixture.elect_reaper("enforce").await;
    let mut tx = fixture.db().pool().begin().await?;
    sizing_pools::reconcile(&mut tx, &epoch, &["fixture".into()]).await?;
    tx.commit().await?;
    let config = || {
        let mut config = settings();
        config.sizing.pools.insert(
            "fixture".into(),
            serde_json::from_value(json!({"mode": "enforce", "enforce": ["memory"]}))
                .expect("valid enforce configuration"),
        );
        config
    };
    let redis = TestRedis::start().await;
    let first = fixture
        .start_replica(fixture.db().clone(), config(), Some(redis.redis().clone()))
        .await;
    let second = fixture
        .start_replica(fixture.db().clone(), config(), Some(redis.redis().clone()))
        .await;
    let live = RedisLiveness::new(Some(redis.redis().clone()));
    let (mut worker, _) = first.connect(WORKER_BEARER, kvm(WORKER)).await;

    let id = enqueue_boot(&fixture, BOOT).await?;
    let boot = ready(&mut worker).await?;
    assert_eq!(boot.job_id, id.get().cast_unsigned());
    assert!(
        boot.grant.is_some(),
        "the failed attempt must have an enforced grant"
    );
    record_heartbeat(&live, WORKER, &worker, &boot).await?;
    let oom = ResourceTelemetry {
        oom_kills: Some(1),
        // KVM attribution treats guest log evidence as weak, not the host counter.
        log_signals: vec![LogSignal::KernelOom.into()],
        ..ResourceTelemetry::default()
    };
    let request = CommitResultRequest {
        telemetry: Some(oom.clone()),
        ..boot_request(&boot, BootFailure::Session)
    };
    let (a, b) = tokio::join!(
        submit(&first, &boot, request.clone()),
        submit(&second, &boot, request)
    );
    assert!(matches!(
        (a?, b?),
        (
            CommitResultStatus::Accepted,
            CommitResultStatus::AlreadyCommitted
        ) | (
            CommitResultStatus::AlreadyCommitted,
            CommitResultStatus::Accepted
        )
    ));
    assert_eq!(
        submit(
            &second,
            &boot,
            CommitResultRequest {
                files: vec![file("logfile"), file("meta")],
                ..boot_request(&boot, BootFailure::Session)
            },
        )
        .await
        .expect_err("a conflicting replay must not replace the result")
        .code(),
        Code::FailedPrecondition
    );
    assert_failed(&fixture, &boot, &["logfile"]).await?;
    assert!(
        !expire_build_job_badhost(fixture.db().pool(), id, WORKER).await?,
        "no host penalty may be recorded for ProjectBoot"
    );
    let target = &fixture.jobs.target;
    let boot_name = BOOT.parse()?;
    let mut conn = fixture.db().pool().acquire().await?;
    assert!(
        telemetry::package_history(&mut conn, target, &boot_name, 2)
            .await?
            .is_empty()
    );
    drop(conn);
    let mut tx = fixture.db().pool().begin().await?;
    assert_eq!(
        profiles::fold_pending(&mut tx, &epoch, 16, ubs_sizing::fit).await?,
        0
    );
    tx.commit().await?;
    let mut conn = fixture.db().pool().acquire().await?;
    let keys = [(target.repository_id, &boot_name)];
    assert!(matches!(
        profiles::load_batch(&mut conn, &target.arch, &keys)
            .await?
            .as_slice(),
        [None]
    ));
    drop(conn);

    // The same KVM session reporting the same evidence without BootFailure
    // must still produce a normal resource retry and a training row.
    finished(&worker, &boot).await?;
    let id = enqueue_boot(&fixture, RECIPE).await?;
    let recipe = ready(&mut worker).await?;
    assert_eq!(recipe.job_id, id.get().cast_unsigned());
    assert_eq!(recipe.grant, boot.grant);
    record_heartbeat(&live, WORKER, &worker, &recipe).await?;
    let request = CommitResultRequest {
        telemetry: Some(oom),
        ..failed_result(&recipe)
    };
    assert_eq!(
        submit(&first, &recipe, request).await?,
        CommitResultStatus::Accepted
    );
    assert_eq!(fixture.location(id).await.state, BuildJobState::Scheduled);
    finished(&worker, &recipe).await?;
    let retry = ready(&mut worker).await?;
    assert_eq!(retry.job_id, recipe.job_id);
    assert_eq!(retry.attempt, recipe.attempt + 1);
    let retry_lease = JobLease::from_wire(retry.job_id, retry.attempt, retry.lease_id)?;
    let mut conn = fixture.db().pool().acquire().await?;
    let context = PgBuildJobs
        .retry_context(&mut conn, retry_lease.job)
        .await?
        .expect("the ordinary retry has a durable retry context");
    assert_eq!(context.state.resource_retries, 1);
    let rows = telemetry::package_history(&mut conn, target, &RECIPE.parse()?, 2).await?;
    let [row] = rows.as_slice() else {
        panic!("the ordinary failure must write one telemetry row, got {rows:?}");
    };
    assert_eq!(
        row.observations.failure_class,
        Some(FailureClass::MemoryWeak)
    );

    drop((conn, leader, worker, first, second));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn project_boot_cannot_settle_a_replaced_lease() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let first = fixture.replica(Some(redis.redis().clone())).await;
    let second = fixture.replica(Some(redis.redis().clone())).await;
    let id = enqueue_boot(&fixture, "replaced-boot").await?;
    let (mut worker, _) = first.connect(WORKER_BEARER, kvm("replaced-kvm")).await;
    let job = assign(&mut worker).await;
    let mut successor = kvm("replaced-kvm");
    successor.resume.push(resume(&job));
    let (mut successor, _) = first.connect(WORKER_BEARER, successor).await;
    let session_response::Message::LeaseRenewed(lease) = reply(&mut successor).await else {
        panic!("new session must receive the replacement lease");
    };
    assert_eq!((lease.job_id, lease.attempt), (job.job_id, job.attempt));
    assert_ne!(lease.lease_id, job.lease_id);

    assert_eq!(
        submit(&first, &job, boot_request(&job, BootFailure::Handshake))
            .await
            .expect_err("the old capability cannot settle the replacement lease")
            .code(),
        Code::FailedPrecondition
    );
    assert_eq!(fixture.location(id).await.committed_lease_id, None);
    let job = AssignJob {
        lease_id: lease.lease_id,
        capability_token: lease.capability_token,
        ..job
    };
    assert_eq!(
        submit(&second, &job, boot_request(&job, BootFailure::Handshake)).await?,
        CommitResultStatus::Accepted
    );
    assert_failed(&fixture, &job, &["logfile"]).await?;

    drop((successor, worker, first, second));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn kvm_session_cannot_resume_a_container_attempt() -> anyhow::Result<()> {
    const WORKER: &str = "executor-changed";
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let first = fixture.replica(Some(redis.redis().clone())).await;
    let id = enqueue_boot(&fixture, "container-attempt").await?;
    let mut worker = first.worker(WORKER, 1).await;
    let original = assign(&mut worker).await;
    assert_eq!(original.job_id, id.get().cast_unsigned());
    let mut profile = kvm(WORKER);
    profile.resume.push(resume(&original));
    let (mut successor, _) = first.connect(WORKER_BEARER, profile).await;
    let session_response::Message::CancelJob(cancel) = reply(&mut successor).await else {
        panic!("the KVM profile must not resume the container selection");
    };
    assert_eq!(
        (cancel.job_id, cancel.attempt),
        (original.job_id, original.attempt)
    );
    assert_eq!(cancel.mode(), WireCancelMode::Discard);
    let location = fixture.location(id).await;
    assert_eq!(location.state, BuildJobState::Dispatched);
    let mut conn = fixture.db().pool().acquire().await?;
    let inputs = PgBuildJobs
        .dispatch_inputs(&mut conn, id)
        .await?
        .expect("container inputs");
    assert_eq!(
        inputs.lease_id.map(|lease| lease.get()),
        Some(original.lease_id)
    );
    assert_eq!(location.committed_lease_id, None);

    drop((conn, successor, worker, first));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn cancellation_takes_precedence_over_project_boot() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let replica = fixture.replica(Some(redis.redis().clone())).await;
    let killed = enqueue_boot(&fixture, "kill-boot").await?;
    let (mut worker, _) = replica.connect(WORKER_BEARER, kvm("kill-kvm")).await;
    let job = assign(&mut worker).await;
    fixture.cancel(&job, CancelMode::Kill).await;
    assert_eq!(
        fixture.location(killed).await.cancel_mode,
        Some(CancelMode::Kill)
    );
    assert_eq!(
        submit(&replica, &job, boot_request(&job, BootFailure::Launch)).await?,
        CommitResultStatus::Accepted,
        "kill permits a final failed result with diagnostics"
    );
    assert_failed(&fixture, &job, &["logfile"]).await?;
    drop(worker);

    let id = enqueue_boot(&fixture, "badhost-boot").await?;
    let (mut worker, _) = replica.connect(WORKER_BEARER, kvm("badhost-kvm")).await;
    let job = assign(&mut worker).await;
    fixture.cancel(&job, CancelMode::BadHost).await;
    assert_eq!(
        submit(&replica, &job, boot_request(&job, BootFailure::Launch))
            .await
            .expect_err("ProjectBoot cannot replace the requested Badhost outcome")
            .code(),
        Code::FailedPrecondition
    );
    let location = fixture.location(id).await;
    assert_eq!(location.cancel_mode, Some(CancelMode::BadHost));
    assert_eq!(location.committed_lease_id, None);
    let badhost = CommitResultRequest {
        outcome: JobOutcome::Badhost.into(),
        ..failed_result(&job)
    };
    assert_eq!(
        submit(&replica, &job, badhost).await?,
        CommitResultStatus::Accepted
    );
    assert_eq!(fixture.location(id).await.state, BuildJobState::Scheduled);
    assert!(
        expire_build_job_badhost(fixture.db().pool(), id, "badhost-kvm").await?,
        "a real Badhost still records the host penalty"
    );

    drop((worker, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}
