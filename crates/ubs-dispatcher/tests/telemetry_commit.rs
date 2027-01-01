#![cfg(feature = "testing")]

mod common;

use common::{DEADLINE, Fixture, assign, failed_result};
use tokio::time::timeout;
use ubs_db::build::telemetry::package_history;
use ubs_dispatcher::testing::{WORKER_BEARER, hello, offer, rpc_request, set_provider};
use ubs_model::types::{BuildOutcome, DiskClass, ExecutionProvider, FailureClass, PackageFormat};
use ubs_proto::WORKER_PROTOCOL_REVISION;
use ubs_proto::worker::v1::{
    CommitResultRequest, CommitResultStatus, ExecutionClass, JobFinished, JobOutcome,
    ResourceTelemetry, ResourceVector, session_request::Message,
};

const GIB: u64 = 1 << 30;
const MAX_STAGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[tokio::test]
async fn malformed_counters_do_not_block_commit_or_change_on_replay() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    let id = fixture.jobs.enqueue_priced("telemetry", 1).await?;
    let (mut worker, welcome) = replica
        .connect(WORKER_BEARER, hello("telemetry-worker", 1))
        .await;
    assert_eq!(welcome.protocol_revision, WORKER_PROTOCOL_REVISION);
    let job = assign(&mut worker).await;
    let charged = job.grant.as_ref().unwrap().charged.unwrap();
    assert_eq!(charged.memory_bytes, 8 * GIB);
    assert_eq!(charged.disk_bytes, 20 * GIB);

    let mut submit = failed_result(&job);
    submit.telemetry = Some(ResourceTelemetry {
        main_wall_ms: Some(MAX_STAGE_MS + 1),
        main_cpu_ms: Some(0),
        setup_cpu_ms: Some(u64::MAX),
        post_wall_ms: Some(MAX_STAGE_MS),
        post_cpu_ms: Some(MAX_STAGE_MS),
        working_set_peak_bytes: Some(u64::MAX),
        disk_peak_bytes: Some(1 << 50),
        disk_evictions: Some(1),
        memory_pressure_us: Some(u64::MAX),
        ..ResourceTelemetry::default()
    });

    let mut client = replica.rpc();
    for (request, expected) in [
        (submit, CommitResultStatus::Accepted),
        (
            CommitResultRequest {
                telemetry: Some(ResourceTelemetry {
                    oom_kills: Some(1),
                    ..ResourceTelemetry::default()
                }),
                ..failed_result(&job)
            },
            CommitResultStatus::AlreadyCommitted,
        ),
    ] {
        let request = rpc_request(request, WORKER_BEARER, Some(&job.capability_token))?;
        let result = timeout(DEADLINE, client.commit_result(request))
            .await??
            .into_inner();
        assert_eq!(result.status, expected as i32);
    }

    let mut connection = fixture.db().pool().acquire().await?;
    let samples = package_history(
        &mut connection,
        &fixture.jobs.target,
        &"telemetry".parse()?,
        10,
    )
    .await?;
    let [row] = samples.as_slice() else {
        panic!("expected a single accepted telemetry row, got {samples:?}");
    };
    assert_eq!(row.job.id, id);
    assert_eq!(row.outcome, BuildOutcome::Failed);
    let actual = row.grant.expect("persisted grant").charged;
    assert_eq!(actual.memory_bytes, charged.memory_bytes);
    assert_eq!(actual.disk_bytes, charged.disk_bytes);
    let sample = &row.observations;
    assert_eq!(sample.failure_class, Some(FailureClass::DiskStrong));
    assert_eq!(sample.main_wall_ms, None);
    assert_eq!(sample.main_cpu_ms, Some(0));
    assert_eq!(sample.post_ms, Some(MAX_STAGE_MS));
    assert_eq!(sample.working_set_peak, None);
    assert_eq!(sample.disk_peak, Some(1 << 50));
    assert_eq!(sample.oom_kills, None);
    let metadata = sample.metadata.as_ref().expect("valid post CPU counter");
    assert_eq!(metadata.setup_cpu_ms, None);
    assert_eq!(metadata.post_cpu_ms, Some(MAX_STAGE_MS));
    assert_eq!(metadata.memory_psi_some_us, None);

    drop((connection, worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn successful_peaks_update_the_next_actual_quota_but_failed_peaks_do_not()
-> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    // A fixed Kubernetes memory shape cannot exercise growth between grants.
    let mut profile = hello("peak-samples", 1);
    set_provider(
        &mut profile,
        ExecutionProvider::Podman,
        ExecutionClass::Container,
    );
    profile.sandbox = "podman".into();
    let mut package = offer("x86_64", PackageFormat::Rpm, false);
    package.disk_classes = vec![
        DiskClass::Fixed { bytes: 20 * GIB },
        DiskClass::Fixed { bytes: 24 * GIB },
    ];
    profile.offers = vec![ubs_proto::execution::encode_offer(&package)];
    let (mut worker, _) = replica.connect(WORKER_BEARER, profile).await;
    let mut client = replica.rpc();
    let quota = |used: ResourceVector| (used.memory_bytes, used.disk_bytes);
    for (outcome, granted, used) in [
        (JobOutcome::Succeeded, (8, 20), (12, 24)),
        (JobOutcome::Failed, (12, 24), (16, 32)),
    ] {
        let id = fixture.jobs.enqueue_priced("peak-samples", 1).await?;
        let job = assign(&mut worker).await;
        assert_eq!(job.job_id, id.get().cast_unsigned());
        assert_eq!(
            quota(job.grant.as_ref().unwrap().charged.unwrap()),
            (granted.0 * GIB, granted.1 * GIB)
        );
        let request = rpc_request(
            CommitResultRequest {
                outcome: outcome.into(),
                telemetry: Some(ResourceTelemetry {
                    memory_peak_bytes: Some(used.0 * GIB),
                    disk_peak_bytes: Some(used.1 * GIB),
                    ..ResourceTelemetry::default()
                }),
                ..failed_result(&job)
            },
            WORKER_BEARER,
            Some(&job.capability_token),
        )?;
        assert_eq!(
            timeout(DEADLINE, client.commit_result(request))
                .await??
                .into_inner()
                .status,
            CommitResultStatus::Accepted as i32,
        );
        worker
            .send(Message::JobFinished(JobFinished {
                job_id: job.job_id,
                attempt: job.attempt,
                outcome: outcome.into(),
                committed: true,
            }))
            .await?;
    }

    let id = fixture.jobs.enqueue_priced("peak-samples", 1).await?;
    let job = assign(&mut worker).await;
    assert_eq!(job.job_id, id.get().cast_unsigned());
    assert_eq!(
        quota(job.grant.as_ref().unwrap().charged.unwrap()),
        (12 * GIB, 24 * GIB)
    );
    drop((worker, replica));
    fixture.close().await;
    Ok(())
}
