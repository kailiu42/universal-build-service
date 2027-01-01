#![cfg(feature = "testing")]

mod common;

use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use common::{
    DEADLINE, Fixture, Replica, assign, assigned, failed_result, heartbeat, reply, resume,
};
use serde_json::json;
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};
use tonic::Code;
use ubs_db::build::jobs::{BuildJobState, JobLease, NewYoctoBuildJob, PgBuildJobs, YoctoBuildJob};
use ubs_db::build::{Target, policies, resolve_target, sizing_pools, telemetry};
use ubs_db::redis::{Redis, RedisOptions};
use ubs_db::source::meta::{ProjectMetaChildren, RepositorySpec};
use ubs_db::source::projects::{PgProjects, ProjectMetaSpec, ProjectRepository};
use ubs_db::storage::{
    NewStorageShard, PgStorageShards, ShardDefault, ShardKind, StorageShardRepository,
};
use ubs_db::testing::TestRedis;
use ubs_db::yocto::plans::{self, PlanIndex};
use ubs_db::yocto::results::{YoctoWaveJob, enqueue_wave};
use ubs_db::yocto::tasks::{self, Completion, TaskKind};
use ubs_db::yocto::{domains, projects};
use ubs_dispatcher::Clock;
use ubs_dispatcher::capability::test_keys;
use ubs_dispatcher::testing::{
    FakeWorker, WORKER_BEARER, hello, lane_hooks, offer, rpc_request, set_provider, settings,
};
use ubs_model::types::{
    ExecutionProvider, IsolationPolicy, JobId, OfferedWorkload, PackageFormat, Prpa, RepoName,
    ResourcePolicy, SizingMode, YoctoExecutor, YoctoTaskSchema,
};
use ubs_model::yocto::{
    YoctoExecution, YoctoInputKind, YoctoInputRef, YoctoJobMode, YoctoJobSpec, YoctoLayerRef,
    YoctoPackageKind, YoctoPlanUnit, YoctoRelease, YoctoRole, YoctoSchemaVersion,
};
use ubs_proto::capability::{CACHE_TICKET_MAX_TTL_SECONDS, StorageAccess, VerifiedCapability};
use ubs_proto::execution::encode_offer;
use ubs_proto::worker::v1::session_request::Message as Request;
use ubs_proto::worker::v1::session_response::Message as Reply;
use ubs_proto::worker::v1::{
    AssignJob, BeginUploadRequest, CancelMode, CommitResultRequest, CommitResultStatus,
    ExecutionClass, Heartbeat, Hello, JobFinished, JobOutcome, JobProgress, JobStarted, Ready,
    ResourceTelemetry, ResourceVector, YoctoBuildOutput,
};
use ubs_proto::yocto::validate_task_payload;
use ubs_proto::{MAX_MESSAGE_BYTES, WORKER_PROTOCOL_REVISION};

const FREE: ResourceVector = ResourceVector {
    cpu_millis: 16_000,
    memory_bytes: 64 << 30,
    disk_bytes: 128 << 30,
};
const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct Composition {
    target: Target,
    domain: i64,
    ancestor: i64,
    project: i64,
}

impl Composition {
    async fn create(fixture: &Fixture) -> anyhow::Result<Self> {
        let mut tx = fixture.db().pool().begin().await?;
        let name = "Yocto:Composition".parse()?;
        let project = PgProjects.create(&mut tx, &name).await?;
        PgProjects.create(&mut tx, &"ubs:bitbake".parse()?).await?;
        PgStorageShards
            .register_shard(
                &mut tx,
                NewStorageShard {
                    kind: ShardKind::Src,
                    name: "layers",
                    internal_url: "http://layers.test",
                    external_url: "https://layers.test/sources",
                    default: ShardDefault::Promote,
                },
            )
            .await?;
        PgProjects.create(&mut tx, &"ubs:layer".parse()?).await?;
        let repo: RepoName = "standard".parse()?;
        let arch = fixture.jobs.epoch.arch.clone();
        PgProjects
            .replace_meta(
                &mut tx,
                project.id,
                &ProjectMetaSpec {
                    children: ProjectMetaChildren {
                        repositories: vec![RepositorySpec {
                            name: repo.clone(),
                            rebuild: None,
                            block: None,
                            linked_build: None,
                            paths: Vec::new(),
                            architectures: vec![arch.clone()],
                        }],
                        ..ProjectMetaChildren::default()
                    },
                    ..ProjectMetaSpec::default()
                },
            )
            .await?;
        projects::install_role(&mut tx, project.id, YoctoRole::Composition).await?;
        let domain = domains::create_domain(&mut tx, "fixture-domain", None)
            .await?
            .id;
        let ancestor = domains::create_domain(&mut tx, "fixture-ancestor", None)
            .await?
            .id;
        domains::set_parent(&mut tx, domain, Some(ancestor)).await?;
        projects::set_domain(&mut tx, project.id, Some(domain)).await?;
        let target = resolve_target(&mut tx, &Prpa::new(name, repo, arch))
            .await?
            .expect("fixture composition target");
        tx.commit().await?;
        Ok(Self {
            target,
            domain,
            ancestor,
            project: project.id,
        })
    }

    async fn set_policy(&self, fixture: &Fixture, policy: &ResourcePolicy) -> anyhow::Result<()> {
        use ubs_db::auth::users::{OidcIdentity, PgUsers, UserProfile, UserRepository};

        let mut tx = fixture.db().pool().begin().await?;
        let editor = PgUsers
            .login_upsert(
                &mut tx,
                OidcIdentity {
                    issuer: "https://dispatcher-fixture.test",
                    subject: "yocto-editor",
                },
                &"yocto-editor".parse()?,
                UserProfile::default(),
            )
            .await?;
        for capability in &policy.capabilities {
            policies::register_capability(&mut tx, capability).await?;
        }
        policies::write(&mut tx, self.project, None, policy, editor.id).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn schedule(&self, fixture: &Fixture, count: usize) -> anyhow::Result<Vec<JobId>> {
        self.schedule_with(fixture, count, |_| false, |_| {}).await
    }

    async fn schedule_with(
        &self,
        fixture: &Fixture,
        count: usize,
        disable_checks: impl Fn(usize) -> bool,
        edit: impl FnOnce(&mut YoctoExecution),
    ) -> anyhow::Result<Vec<JobId>> {
        let mut tx = fixture.db().pool().begin().await?;
        let digest = A.parse()?;
        let arch_epoch = &fixture.jobs.epoch;
        let generation = plans::request(&mut tx, &self.target).await?;
        let context = tasks::store_context(&mut tx, &self.target, &digest, &json!({})).await?;
        let task_id = plans::start_plan(
            &mut tx,
            arch_epoch,
            &self.target,
            generation,
            context,
            NonZeroU16::MIN,
        )
        .await?
        .expect("schedule fixture plan");
        let claims = tasks::claim(&mut tx, TaskKind::Plan, 1, Duration::from_secs(60)).await?;
        let [claim] = claims.as_slice() else {
            anyhow::bail!("expected one fixture plan task")
        };
        tasks::complete(
            &mut tx,
            claim.lease,
            Completion::Planned {
                blob_sha256: &digest,
                stats: &json!({}),
            },
        )
        .await?;
        let units = (0..count)
            .map(|index| {
                Ok(YoctoPlanUnit {
                    unit: format!("recipe:slot-{index}").try_into()?,
                    pn: format!("recipe-{index}"),
                    kind: YoctoPackageKind::Recipe,
                    layer: "ubs:layer".parse()?,
                    recipe_path: "recipes/recipe.bb".parse()?,
                    appends: Vec::new(),
                    signature: digest.clone(),
                    dependencies: Vec::new(),
                    missing_sstate: Vec::new(),
                    downloads: Vec::new(),
                    skip_reason: None,
                    reason: None,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let plan_id = plans::ingest(
            &mut tx,
            arch_epoch,
            &self.target,
            task_id,
            Some(PlanIndex {
                blob_sha256: &digest,
                units: &units,
            }),
        )
        .await?;
        let mut execution = ubs_db::testing::yocto_execution();
        execution.domain_chain = vec![self.domain, self.ancestor];
        execution.layers.push(YoctoLayerRef {
            project: "ubs:layer".parse()?,
            snapshot_id: 42,
            commit: execution.bitbake.commit.clone(),
            subdir: Some("layers/meta-fixture".parse()?),
            mount: "fixture".into(),
        });
        execution.local_conf = "MACHINE = \"qemux86-64\"\n".into();
        execution
            .revisions
            .insert("recipe-0".into(), execution.bitbake.commit.clone());
        edit(&mut execution);
        let mut spec = YoctoJobSpec {
            version: YoctoSchemaVersion::V1,
            plan_id,
            mode: if count == 1 {
                YoctoJobMode::Batch
            } else {
                YoctoJobMode::Precise
            },
            mode_reason: None,
            execution: Some(execution),
            inputs: vec![YoctoInputRef {
                domain: self.ancestor,
                kind: YoctoInputKind::Download,
                path: "foo.tar.gz".into(),
                sha256: B.parse()?,
            }],
            ignore_sstate: vec!["recipe-0".into()],
            check_disabled_units: Vec::new(),
        };
        let set_check_policy = |spec: &mut YoctoJobSpec, index| {
            spec.check_disabled_units.clear();
            if disable_checks(index) {
                spec.check_disabled_units.push(units[index].unit.clone());
            }
        };
        let jobs = if let [unit] = units.as_slice() {
            set_check_policy(&mut spec, 0);
            enqueue_wave(
                &mut tx,
                arch_epoch,
                &self.target,
                &spec,
                &[YoctoWaveJob {
                    job_name: unit.unit.as_str(),
                    units: std::slice::from_ref(&unit.unit),
                    dispatch_score: 100.0,
                }],
            )
            .await?
        } else {
            // These protocol tests need claimable slots, not scheduler wave bookkeeping.
            let mut jobs = Vec::with_capacity(units.len());
            for (index, unit) in units.iter().enumerate() {
                let name = unit.unit.as_str();
                set_check_policy(&mut spec, index);
                let id = PgBuildJobs
                    .create_yocto(
                        &mut tx,
                        arch_epoch,
                        NewYoctoBuildJob {
                            target: &self.target,
                            slot: u32::try_from(index + 1)?,
                            job_name: name,
                            plan_digest: &digest,
                            task_spec: &spec,
                            dispatch_score: if spec.check_disabled_units.is_empty() {
                                100.0
                            } else {
                                200.0
                            },
                        },
                    )
                    .await?;
                let inserted = sqlx::query(
                    "INSERT INTO yocto_job_units (job_id, plan_id, unit, expected_signature)
                     SELECT $1, plan_id, unit, signature FROM yocto_plan_units
                     WHERE plan_id = $2 AND unit = $3",
                )
                .bind(id.get())
                .bind(plan_id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
                anyhow::ensure!(
                    inserted.rows_affected() == 1,
                    "expected one plan member for {name}"
                );
                jobs.push(id);
            }
            jobs
        };
        tx.commit().await?;
        Ok(jobs)
    }
}

fn yocto_worker(id: &str, class: ExecutionClass) -> Hello {
    let mut profile = hello(id, 1);
    let provider = if class == ExecutionClass::Kvm {
        ExecutionProvider::Kvm
    } else {
        ExecutionProvider::Kubernetes
    };
    set_provider(&mut profile, provider, class);
    profile.offers = vec![yocto_offer(
        A,
        vec![YoctoTaskSchema::V1, YoctoTaskSchema::V2],
    )];
    profile.capacity = Some(FREE);
    profile
}

fn yocto_offer(
    digest: &str,
    task_schemas: Vec<YoctoTaskSchema>,
) -> ubs_proto::worker::v1::ExecutionOffer {
    let mut offer = offer("x86_64", PackageFormat::Rpm, false);
    offer.workload = OfferedWorkload::Yocto {
        executor: YoctoExecutor {
            release: YoctoRelease::Scarthgap,
            manifest_digest: digest.parse().expect("fixture executor digest"),
        },
        task_schemas,
    };
    encode_offer(&offer)
}

async fn ready(worker: &FakeWorker) -> anyhow::Result<()> {
    worker
        .send(Request::Ready(Ready {
            free_slots: 1,
            free: Some(FREE),
        }))
        .await?;
    Ok(())
}

async fn started(worker: &FakeWorker, job: &AssignJob) -> anyhow::Result<()> {
    worker
        .send(Request::JobStarted(JobStarted {
            job_id: job.job_id,
            attempt: job.attempt,
            slot: 0,
        }))
        .await?;
    Ok(())
}

async fn yocto_job(fixture: &Fixture, id: JobId) -> anyhow::Result<YoctoBuildJob> {
    let mut conn = fixture.db().pool().acquire().await?;
    Ok(PgBuildJobs
        .yocto_job(&mut conn, id)
        .await?
        .expect("fixture Yocto job"))
}

async fn scan(replica: &Replica, worker: &FakeWorker) -> anyhow::Result<()> {
    let hooks = lane_hooks(&replica.gateway);
    let (_, batches) = hooks.batch_counts();
    ready(worker).await?;
    timeout(DEADLINE, hooks.wait_for_batches(batches + 1)).await?;
    Ok(())
}

async fn enable_enforce(fixture: &Fixture) -> anyhow::Result<()> {
    let (_leader, epoch) = fixture.elect_reaper("yocto-enforce").await;
    let mut tx = fixture.db().pool().begin().await?;
    sizing_pools::reconcile(&mut tx, &epoch, &["fixture".into()]).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn typed_lane_enforces_executor_pool_labels_and_isolation() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    composition
        .set_policy(
            &fixture,
            &ResourcePolicy {
                worker_pool: Some("fixture".into()),
                capabilities: ["a-feature".to_owned()].into(),
                ..ResourcePolicy::default()
            },
        )
        .await?;
    let typed = composition.schedule(&fixture, 1).await?[0];
    let package = fixture.enqueue("ordinary").await;
    let mut config = settings();
    config.sizing.pools.insert(
        "fixture".into(),
        serde_json::from_value(json!({"mode": "shadow"}))?,
    );
    let shadow = fixture.replica_with(fixture.db().clone(), config).await;
    enable_enforce(&fixture).await?;
    let mut config = settings();
    config.sizing.pools.insert(
        "fixture".into(),
        serde_json::from_value(json!({"mode": "enforce", "enforce": ["disk"]}))?,
    );
    let enforce = fixture.replica_with(fixture.db().clone(), config).await;

    for (index, replica) in [&shadow, &enforce].into_iter().enumerate() {
        for (case, mut profile) in [
            (
                "executor",
                Hello {
                    offers: vec![yocto_offer(
                        B,
                        vec![YoctoTaskSchema::V1, YoctoTaskSchema::V2],
                    )],
                    ..yocto_worker("other-executor", ExecutionClass::Kvm)
                },
            ),
            (
                "class",
                yocto_worker("container", ExecutionClass::Container),
            ),
            (
                "pool",
                Hello {
                    pool: "other".into(),
                    ..yocto_worker("other-pool", ExecutionClass::Kvm)
                },
            ),
            (
                "capability",
                yocto_worker("missing-cap", ExecutionClass::Kvm),
            ),
        ] {
            profile.worker_id.push_str(&index.to_string());
            if case != "capability" {
                profile.capabilities.push("a-feature".into());
            }
            let (worker, _) = replica.connect(WORKER_BEARER, profile).await;
            scan(replica, &worker).await?;
            assert_eq!(
                yocto_job(&fixture, typed).await?.state,
                BuildJobState::Scheduled,
                "{case}"
            );
            assert_eq!(
                fixture.location(package).await.state,
                BuildJobState::Scheduled,
                "{case}"
            );
        }
    }

    let mut ordinary = hello("ordinary", 1);
    ordinary.capabilities = vec!["a-feature".into()];
    let (mut ordinary, _) = shadow.connect(WORKER_BEARER, ordinary).await;
    let assignment = assign(&mut ordinary).await;
    assert_eq!(assignment.job_id, package.get().cast_unsigned());
    assert!(assignment.yocto_task.is_none());
    assert!(!assignment.buildinfo.is_empty());
    let forged = CommitResultRequest {
        yocto_output: Some(YoctoBuildOutput {
            schema_version: 1,
            ..Default::default()
        }),
        ..failed_result(&assignment)
    };
    assert_eq!(
        submit(&shadow, &assignment, forged)
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );

    let mut dedicated = yocto_worker("dedicated", ExecutionClass::Kvm);
    dedicated.capabilities.push("a-feature".into());
    let (mut dedicated, welcome) = enforce.connect(WORKER_BEARER, dedicated).await;
    assert_eq!(welcome.protocol_revision, WORKER_PROTOCOL_REVISION);
    ready(&dedicated).await?;
    let assignment = assigned(&mut dedicated).await;
    assert_eq!(assignment.job_id, typed.get().cast_unsigned());
    assert!(assignment.grant.is_some());
    assert!(
        assignment.cache_ticket.is_empty(),
        "KVM Yocto has no relay ticket"
    );
    let lease = JobLease::from_wire(assignment.job_id, assignment.attempt, assignment.lease_id)?;
    let mut conn = fixture.db().pool().acquire().await?;
    let record = PgBuildJobs
        .resource_grant(&mut conn, lease.job)
        .await?
        .expect("stored grant");
    assert_eq!(record.mode, SizingMode::Enforce);
    drop((conn, ordinary, dedicated, shadow, enforce));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn hello_rejects_old_revisions_and_reserved_routing_labels() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let replica = fixture.replica(None).await;
    for revision in 1..WORKER_PROTOCOL_REVISION {
        let mut profile = yocto_worker("old-revision", ExecutionClass::Kvm);
        profile.protocol_revision = revision;
        let mut worker = FakeWorker::connect(&mut replica.rpc(), WORKER_BEARER, profile).await?;
        assert!(matches!(
            reply(&mut worker).await,
            Reply::UpgradeRequired(_)
        ));
    }
    for label in ["yocto", "native-kvm-rpm-v1", "pesign-followup-v1"] {
        let mut profile = hello("forged-label", 1);
        profile.capabilities.push(label.into());
        let rejection = match FakeWorker::connect(&mut replica.rpc(), WORKER_BEARER, profile).await
        {
            Ok(mut worker) => timeout(DEADLINE, worker.recv()).await?.unwrap_err(),
            Err(status) => status,
        };
        assert_eq!(rejection.code(), Code::InvalidArgument);
    }
    drop(replica);
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn package_and_yocto_offers_share_the_same_slot_credit() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    let package = fixture.enqueue("shared-credit-rpm").await;
    let typed = composition.schedule(&fixture, 1).await?[0];
    enable_enforce(&fixture).await?;
    let mut config = settings();
    config.sizing.pools.insert(
        "fixture".into(),
        serde_json::from_value(json!({"mode": "enforce", "enforce": ["disk"]}))?,
    );
    let replica = fixture.replica_with(fixture.db().clone(), config).await;
    let mut profile = yocto_worker("mixed-workload", ExecutionClass::Kata);
    profile
        .offers
        .push(encode_offer(&offer("x86_64", PackageFormat::Rpm, false)));
    let (mut worker, _) = replica.connect(WORKER_BEARER, profile).await;

    ready(&worker).await?;
    let first = assigned(&mut worker).await;
    assert!(
        timeout(Duration::from_millis(50), worker.recv())
            .await
            .is_err(),
        "simultaneous eligible workloads must not reuse the pending credit"
    );
    started(&worker, &first).await?;
    ready(&worker).await?;
    assert!(
        timeout(Duration::from_millis(50), worker.recv())
            .await
            .is_err(),
        "newly advertised credit cannot exceed the occupied slot limit"
    );
    let is_yocto = first.yocto_task.is_some();
    let (first_id, other_id) = if is_yocto {
        assert_eq!(fixture.location(package).await.job.attempt.get(), 0);
        (typed, package)
    } else {
        assert_eq!(yocto_job(&fixture, typed).await?.job.attempt.get(), 0);
        (package, typed)
    };
    assert_eq!(first.job_id, first_id.get().cast_unsigned());
    assert_eq!(
        submit(&replica, &first, diagnostics(&first, JobOutcome::Failed)).await?,
        CommitResultStatus::Accepted
    );
    worker
        .send(Request::JobFinished(JobFinished {
            job_id: first.job_id,
            attempt: first.attempt,
            outcome: JobOutcome::Failed.into(),
            committed: true,
        }))
        .await?;

    ready(&worker).await?;
    let second = assigned(&mut worker).await;
    assert_eq!(second.job_id, other_id.get().cast_unsigned());
    assert_eq!(second.attempt, 1);
    assert_ne!(second.yocto_task.is_some(), is_yocto);
    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn frozen_assignment_grants_are_scoped_and_survive_renewal_and_resume() -> anyhow::Result<()>
{
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let cache = redis.redis();
    let composition = Composition::create(&fixture).await?;
    let typed = composition.schedule(&fixture, 1).await?[0];
    let replica = fixture.replica(Some(cache.clone())).await;
    let mut profile = yocto_worker("dedicated", ExecutionClass::Kata);
    profile.hardware.as_mut().unwrap().disk = FREE.disk_bytes;
    let (mut worker, _) = replica.connect(WORKER_BEARER, profile.clone()).await;
    let assignment = assign(&mut worker).await;
    assert_eq!(assignment.job_id, typed.get().cast_unsigned());
    assert!(assignment.buildinfo.is_empty());
    assert!(assignment.recovery_proof.is_empty());
    assert_eq!(
        assignment
            .grant
            .as_ref()
            .unwrap()
            .charged
            .as_ref()
            .unwrap()
            .disk_bytes,
        FREE.disk_bytes,
        "the frozen grant carries the slot's static disk allocation"
    );
    let task = assignment.yocto_task.as_ref().expect("typed assignment");
    validate_task_payload(task)?;
    assert_eq!(task.units, ["recipe:slot-0"]);
    assert_eq!(task.ignore_sstate, ["recipe-0"]);
    assert_eq!(task.layers[0].storage_url, "https://layers.test/sources");
    assert_eq!(task.layers[0].subdir, "layers/meta-fixture");
    assert_eq!(task.inputs[0].sha256, B);
    assert_eq!(task.inputs[0].domain, composition.ancestor);
    let execution = task.execution.as_ref().expect("frozen execution");
    assert_eq!(
        execution.bitbake.as_ref().unwrap().storage_url,
        "https://storage.test"
    );
    assert_eq!(execution.local_conf, "MACHINE = \"qemux86-64\"\n");
    assert_eq!(
        execution.domain_chain,
        [composition.domain, composition.ancestor]
    );
    assert_eq!(execution.revisions["recipe-0"], "a".repeat(40));
    scoped(&fixture, &composition, &assignment)?;
    let begin = rpc_request(
        BeginUploadRequest {
            job_id: assignment.job_id,
            attempt: assignment.attempt,
        },
        WORKER_BEARER,
        Some(&assignment.capability_token),
    )?;
    assert!(
        replica
            .rpc()
            .begin_upload(begin)
            .await?
            .get_ref()
            .upload_url
            .starts_with("https://storage.test/")
    );

    started(&worker, &assignment).await?;
    fixture.advance_to_renewal(&assignment);
    worker
        .send(Request::JobProgress(progress_report(&assignment, 5)))
        .await?;
    let original_sample = wait_for_progress(cache, &assignment, 5).await?;
    assert_eq!(original_sample["unit"], "recipe:slot-0");
    assert!(original_sample.get("sstate").is_none());
    assert_eq!(
        original_sample["expires_at_ms"].as_i64().unwrap()
            - original_sample["sampled_at_ms"].as_i64().unwrap(),
        30_000
    );
    assert!(
        timeout(Duration::from_millis(50), worker.recv())
            .await
            .is_err()
    );
    worker.send(heartbeat(&assignment)).await?;
    let Reply::LeaseRenewed(renewed) = reply(&mut worker).await else {
        panic!("heartbeat must renew the active Yocto lease");
    };
    assert_eq!(renewed.lease_id, assignment.lease_id);
    assert_ne!(renewed.cache_ticket, assignment.cache_ticket);
    scoped(
        &fixture,
        &composition,
        &AssignJob {
            lease_expires_at: renewed.lease_expires_at,
            capability_token: renewed.capability_token,
            cache_ticket: renewed.cache_ticket,
            ..assignment.clone()
        },
    )?;

    profile.resume = vec![resume(&assignment)];
    let (mut worker2, _) = replica.connect(WORKER_BEARER, profile).await;
    let Reply::LeaseRenewed(handed) = reply(&mut worker2).await else {
        panic!("handover must renew without resending the assignment");
    };
    assert_ne!(handed.lease_id, assignment.lease_id);
    let current = AssignJob {
        lease_id: handed.lease_id,
        lease_expires_at: handed.lease_expires_at,
        capability_token: handed.capability_token,
        cache_ticket: handed.cache_ticket,
        ..assignment.clone()
    };
    scoped(&fixture, &composition, &current)?;
    assert!(read_progress(cache, &current).await?.is_none());
    worker2
        .send(Request::JobProgress(JobProgress {
            sstate_hits: Some(4),
            sstate_queries: Some(7),
            ..progress_report(&current, 1)
        }))
        .await?;
    assert_eq!(
        wait_for_progress(cache, &current, 1).await?["sstate"],
        json!({"hits": 4, "queries": 7})
    );
    assert_eq!(
        submit(&replica, &assignment, failed_result(&assignment))
            .await
            .unwrap_err()
            .code(),
        Code::FailedPrecondition,
    );
    fixture
        .cancel(&current, ubs_db::build::jobs::CancelMode::Discard)
        .await;
    let Reply::CancelJob(cancelled) = reply(&mut worker2).await else {
        panic!("Yocto worker must receive cancellation");
    };
    assert_eq!(cancelled.mode(), CancelMode::Discard);
    worker2
        .send(Request::JobProgress(progress_report(&current, 2)))
        .await?;
    worker2
        .send(Request::JobFinished(JobFinished {
            job_id: current.job_id,
            attempt: current.attempt,
            outcome: JobOutcome::Unspecified.into(),
            committed: false,
        }))
        .await?;
    timeout(DEADLINE, async {
        loop {
            let job = yocto_job(&fixture, typed).await?;
            if job.state == BuildJobState::Cancelled {
                assert!(job.committed_lease_id.is_none());
                break Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await??;
    assert_eq!(
        read_progress(cache, &current).await?.unwrap()["sequence"],
        1
    );
    drop((worker, worker2, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

fn progress_report(assignment: &AssignJob, sequence: u64) -> JobProgress {
    JobProgress {
        job_id: assignment.job_id,
        attempt: assignment.attempt,
        lease_id: assignment.lease_id,
        unit: "recipe:slot-0".into(),
        sequence,
        completed: 1,
        total: 2,
        ..JobProgress::default()
    }
}

#[tokio::test]
async fn long_yocto_lease_refreshes_only_the_relay_ticket() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    composition.schedule(&fixture, 1).await?;
    let mut config = settings();
    config.lease_duration = serde_json::from_value(json!("30m"))?;
    config.heartbeat_ttl = serde_json::from_value(json!("12m"))?;
    let replica = fixture.replica_with(fixture.db().clone(), config).await;
    let (mut worker, welcome) = replica
        .connect(WORKER_BEARER, yocto_worker("relay", ExecutionClass::Kata))
        .await;
    assert!(u64::from(welcome.heartbeat_interval) <= CACHE_TICKET_MAX_TTL_SECONDS / 3);
    let assignment = assign(&mut worker).await;
    started(&worker, &assignment).await?;
    let (_, keys) = test_keys();
    let now = fixture.clock.now().unix_timestamp().try_into()?;
    let first = keys.verify_cache_ticket(&assignment.cache_ticket, now)?;
    assert_eq!(first.not_after(), now + CACHE_TICKET_MAX_TTL_SECONDS);
    assert!(first.not_after() < assignment.lease_expires_at);

    fixture
        .clock
        .advance(Duration::from_secs(CACHE_TICKET_MAX_TTL_SECONDS / 2));
    worker.send(heartbeat(&assignment)).await?;
    let Reply::LeaseRenewed(renewed) = reply(&mut worker).await else {
        panic!("a live Busy slot must refresh its relay ticket before it expires");
    };
    assert_eq!(renewed.lease_expires_at, assignment.lease_expires_at);
    assert_eq!(renewed.capability_token, assignment.capability_token);
    let now = fixture.clock.now().unix_timestamp().try_into()?;
    let refreshed = keys.verify_cache_ticket(&renewed.cache_ticket, now)?;
    assert_eq!(refreshed.lease(), first.lease());
    assert_eq!(refreshed.not_after(), now + CACHE_TICKET_MAX_TTL_SECONDS);
    assert!(refreshed.not_after() < renewed.lease_expires_at);
    assert!(refreshed.can_write(composition.domain));
    assert!(refreshed.can_read(composition.ancestor));
    assert!(!refreshed.can_write(composition.ancestor));

    fixture
        .clock
        .advance(Duration::from_secs(CACHE_TICKET_MAX_TTL_SECONDS / 2));
    fixture
        .cancel(&assignment, ubs_db::build::jobs::CancelMode::Discard)
        .await;
    worker.send(heartbeat(&assignment)).await?;
    let Reply::CancelJob(cancelled) = reply(&mut worker).await else {
        panic!("cancellation must take precedence over a due refresh");
    };
    assert_eq!(cancelled.mode(), CancelMode::Discard);
    assert!(
        timeout(Duration::from_millis(50), worker.recv())
            .await
            .is_err()
    );

    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

async fn read_progress(
    cache: &Redis,
    assignment: &AssignJob,
) -> anyhow::Result<Option<serde_json::Value>> {
    let key = format!(
        "{}:{}:{}",
        assignment.job_id, assignment.attempt, assignment.lease_id
    );
    cache
        .get_cache("yocto-progress", 1, &key)
        .await?
        .map(|value| serde_json::from_slice(&value))
        .transpose()
        .map_err(Into::into)
}

async fn wait_for_progress(
    cache: &Redis,
    assignment: &AssignJob,
    sequence: u64,
) -> anyhow::Result<serde_json::Value> {
    timeout(DEADLINE, async {
        loop {
            if let Some(value) = read_progress(cache, assignment).await?
                && value["sequence"] == sequence
            {
                return Ok(value);
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn progress_with_a_stalled_redis_does_not_gate_renewal_or_commit() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let redis = Redis::new(
        format!("redis://{}/", listener.local_addr()?),
        RedisOptions {
            command_timeout: Duration::from_secs(2),
            ..RedisOptions::default()
        },
    )?;
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    composition.schedule(&fixture, 1).await?;
    let replica = fixture.replica(Some(redis)).await;
    let (mut worker, _) = replica
        .connect(
            WORKER_BEARER,
            yocto_worker("slow-redis", ExecutionClass::Kvm),
        )
        .await;
    let assignment = assign(&mut worker).await;
    started(&worker, &assignment).await?;
    fixture.advance_to_renewal(&assignment);
    for sequence in 1..=10 {
        worker
            .send(Request::JobProgress(progress_report(&assignment, sequence)))
            .await?;
    }
    // Accept the TCP connection without answering Redis. Keep it open until
    // both the control response and the terminal commit have succeeded.
    let (stalled, _) = timeout(DEADLINE, listener.accept()).await??;
    worker.send(heartbeat(&assignment)).await?;
    let Reply::LeaseRenewed(renewed) = reply(&mut worker).await else {
        panic!("the Redis backlog must not prevent lease renewal");
    };
    assert_eq!(renewed.lease_id, assignment.lease_id);
    assert_eq!(
        submit(
            &replica,
            &assignment,
            diagnostics(&assignment, JobOutcome::Badhost)
        )
        .await?,
        CommitResultStatus::Accepted
    );

    drop((worker, replica, stalled));
    fixture.close().await;
    Ok(())
}

fn scoped(fixture: &Fixture, composition: &Composition, job: &AssignJob) -> anyhow::Result<()> {
    let (_, keys) = test_keys();
    let now = fixture.clock.now().unix_timestamp().try_into()?;
    let ticket = keys.verify_cache_ticket(&job.cache_ticket, now)?;
    assert_eq!(ticket.lease(), (job.job_id, job.attempt, job.lease_id));
    assert!(ticket.not_after() <= job.lease_expires_at);
    assert!(ticket.not_after() <= now + CACHE_TICKET_MAX_TTL_SECONDS);
    assert!(ticket.can_read(composition.domain));
    assert!(ticket.can_read(composition.ancestor));
    assert!(!ticket.can_read(composition.domain.max(composition.ancestor) + 1));
    assert!(ticket.can_write(composition.domain));
    assert!(!ticket.can_write(composition.ancestor));
    assert!(keys.verify(&job.cache_ticket, now).is_err());

    let cap: VerifiedCapability = keys.verify(&job.capability_token, now)?;
    cap.ensure_lease(job.job_id, job.attempt, job.lease_id)?;
    assert!(!cap.project_boot_capable());
    for access in [
        StorageAccess::ReadLayer {
            project: "ubs:bitbake",
            snapshot_id: 1,
        },
        StorageAccess::ReadLayer {
            project: "ubs:layer",
            snapshot_id: 42,
        },
        StorageAccess::ReadCache {
            domain: composition.domain,
        },
        StorageAccess::ReadCache {
            domain: composition.ancestor,
        },
        StorageAccess::WriteCache {
            domain: composition.domain,
        },
        StorageAccess::WriteIncoming {
            job_id: job.job_id,
            attempt: job.attempt,
        },
    ] {
        cap.authorize(&access)?;
    }
    for access in [
        StorageAccess::ReadLayer {
            project: "ubs:layer",
            snapshot_id: 1,
        },
        StorageAccess::WriteCache {
            domain: composition.ancestor,
        },
        StorageAccess::ReadCache {
            domain: composition.ancestor + 1,
        },
        StorageAccess::WriteIncoming {
            job_id: job.job_id,
            attempt: job.attempt + 1,
        },
        StorageAccess::ReadBinary {
            project: "Yocto:Composition",
            repository: "standard",
            arch: "x86_64",
        },
    ] {
        assert!(cap.authorize(&access).is_err(), "{access:?}");
    }
    Ok(())
}

#[tokio::test]
async fn baseline_yocto_worker_gets_the_frozen_check_policy_offer() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    let jobs = composition
        .schedule_with(&fixture, 2, |index| index == 0, |_| {})
        .await?;
    let (disabled, enabled) = (jobs[0], jobs[1]);
    let mut settings = settings();
    settings.yocto.domain_concurrency.default = NonZeroU32::new(2).expect("two test slots");
    let replica = fixture.replica_with(fixture.db().clone(), settings).await;
    let mut v1_only = yocto_worker("schema-v1", ExecutionClass::Kvm);
    v1_only.offers = vec![yocto_offer(A, vec![YoctoTaskSchema::V1])];
    let (mut v1_only, _) = replica.connect(WORKER_BEARER, v1_only).await;
    let first = assign(&mut v1_only).await;
    assert_eq!(first.job_id, enabled.get().cast_unsigned());
    let task = first.yocto_task.expect("typed assignment");
    assert_eq!(task.schema_version, 1);
    assert!(task.check_disabled_units.is_empty());
    assert_eq!(yocto_job(&fixture, disabled).await?.job.attempt.get(), 0);

    let (mut baseline, _) = replica
        .connect(WORKER_BEARER, yocto_worker("baseline", ExecutionClass::Kvm))
        .await;
    let offer = assign(&mut baseline).await;
    assert_eq!(offer.job_id, disabled.get().cast_unsigned());
    assert_eq!(offer.attempt, 1);
    let task = offer.yocto_task.expect("typed assignment");
    assert_eq!(task.schema_version, 2);
    assert_eq!(task.check_disabled_units, ["recipe:slot-0"]);

    drop((baseline, v1_only, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn baseline_yocto_session_resumes_v2_without_changing_the_attempt() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    let job = composition
        .schedule_with(&fixture, 1, |_| true, |_| {})
        .await?[0];
    let replica = fixture.replica(None).await;
    let mut baseline = yocto_worker("dedicated", ExecutionClass::Kvm);
    let (mut worker, _) = replica.connect(WORKER_BEARER, baseline.clone()).await;
    let assignment = assign(&mut worker).await;
    assert_eq!(assignment.job_id, job.get().cast_unsigned());
    assert!(assignment.buildinfo.is_empty());
    let task = assignment.yocto_task.as_ref().expect("typed assignment");
    assert_eq!(task.schema_version, 2);
    assert_eq!(task.check_disabled_units, ["recipe:slot-0"]);

    validate_task_payload(task)?;
    let original = JobLease::from_wire(assignment.job_id, assignment.attempt, assignment.lease_id)?;

    let other_replica = fixture.replica(None).await;
    for (destination, mut mismatched) in [
        (&other_replica, baseline.clone()),
        (
            &replica,
            Hello {
                offers: vec![yocto_offer(A, vec![YoctoTaskSchema::V1])],
                ..baseline.clone()
            },
        ),
        (&replica, yocto_worker("dedicated", ExecutionClass::Kata)),
    ] {
        mismatched.resume.push(resume(&assignment));
        let (mut unsupported, _) = destination.connect(WORKER_BEARER, mismatched).await;
        let Reply::CancelJob(cancel) = reply(&mut unsupported).await else {
            panic!("a mismatched session must not resume the attempt");
        };
        assert_eq!(cancel.job_id, assignment.job_id);
        assert_eq!(cancel.attempt, assignment.attempt);
        assert_eq!(cancel.mode(), CancelMode::Discard);
        let current = yocto_job(&fixture, job).await?;
        assert_eq!(current.job, original.job);
        assert_eq!(current.lease_id, Some(original.lease_id));
    }

    baseline.resume.push(resume(&assignment));
    let (mut successor, _) = replica.connect(WORKER_BEARER, baseline).await;
    let Reply::LeaseRenewed(renewed) = reply(&mut successor).await else {
        panic!("a baseline Yocto worker can resume the attempt");
    };
    assert_eq!(renewed.job_id, assignment.job_id);
    assert_eq!(renewed.attempt, assignment.attempt);
    assert_eq!(renewed.lease_id, assignment.lease_id + 1);
    let current = yocto_job(&fixture, job).await?;
    assert_eq!(current.job, original.job);
    assert_eq!(
        current.lease_id.map(|lease| lease.get()),
        Some(renewed.lease_id)
    );
    drop((successor, worker, other_replica, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn missing_source_route_releases_the_lease_without_offering_the_job() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    let missing = "ubs:missing-source".parse()?;
    let id = composition
        .schedule_with(
            &fixture,
            1,
            |_| false,
            |execution| {
                execution.bitbake.project = missing;
            },
        )
        .await?[0];
    let replica = fixture.replica(None).await;
    let (mut worker, _) = replica
        .connect(
            WORKER_BEARER,
            yocto_worker("dedicated", ExecutionClass::Kvm),
        )
        .await;
    let mut claimed = lane_hooks(&replica.gateway).hold_next_claim();
    ready(&worker).await?;
    timeout(DEADLINE, claimed.entered()).await?;
    let active = yocto_job(&fixture, id).await?;
    assert_eq!(active.state, BuildJobState::Dispatched);
    claimed.release();
    timeout(DEADLINE, async {
        loop {
            let released = yocto_job(&fixture, id).await?;
            if released.state == BuildJobState::Scheduled {
                assert_eq!(released.job, active.job);
                assert!(released.lease_id.is_none());
                break Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await??;
    assert!(
        timeout(Duration::from_millis(50), worker.recv())
            .await
            .is_err()
    );
    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn oversized_assignment_releases_the_lease_without_offering_the_job() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    let jobs = composition.schedule(&fixture, 2).await?;
    let (oversized, valid) = (jobs[0], jobs[1]);

    // Simulate a job persisted without the scheduler's wire-size check. The
    // cache paths alone exceed the message limit; every input is valid.
    let sha256 = B.parse::<ubs_model::types::Sha256>()?;
    let prefix = format!("fixture/{}/", "a".repeat(4000));
    let inputs: Vec<_> = (0..=MAX_MESSAGE_BYTES / prefix.len())
        .map(|index| YoctoInputRef {
            domain: composition.ancestor,
            kind: YoctoInputKind::Plan,
            path: format!("{prefix}plan-{index}"),
            sha256: sha256.clone(),
        })
        .collect();
    sqlx::query(
        "UPDATE build_jobs SET task_spec = jsonb_set(task_spec, '{inputs}', $2)
         WHERE id = $1",
    )
    .bind(oversized.get())
    .bind(sqlx::types::Json(inputs))
    .execute(fixture.db().pool())
    .await?;

    let replica = fixture.replica(None).await;
    let (mut worker, _) = replica
        .connect(
            WORKER_BEARER,
            yocto_worker("dedicated", ExecutionClass::Kvm),
        )
        .await;
    let mut claimed = lane_hooks(&replica.gateway).hold_next_claim();
    ready(&worker).await?;
    timeout(DEADLINE, claimed.entered()).await?;
    let claim_state = || {
        sqlx::query_as::<_, (String, i32, Option<i64>)>(
            "SELECT state, attempt, lease_id FROM build_jobs WHERE id = $1",
        )
        .bind(oversized.get())
        .fetch_one(fixture.db().pool())
    };
    let (state, active_attempt, lease_id) = claim_state().await?;
    assert_eq!(state, "dispatched");
    assert!(lease_id.is_some());
    claimed.release();

    // Wait on the committed lease state, without repeatedly decoding the input payload.
    timeout(DEADLINE, async {
        loop {
            let (state, attempt, lease_id) = claim_state().await?;
            if state == "scheduled" {
                assert_eq!(attempt, active_attempt);
                assert!(lease_id.is_none());
                return Ok::<_, sqlx::Error>(());
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("oversized assignment released in time")?;

    // The first reply after Ready is the valid offer, with no extra credit
    // granted by the worker. It also proves the previous claim was handled.
    let assignment = assigned(&mut worker).await;
    assert_eq!(assignment.job_id, valid.get().cast_unsigned());

    drop((worker, replica));
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn domain_cap_applies_across_replicas_and_accepts_a_named_override() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let redis_client = redis.redis();
    let composition = Composition::create(&fixture).await?;
    let jobs = composition
        .schedule_with(&fixture, 2, |_| true, |_| {})
        .await?;
    let a = fixture.replica(Some(redis_client.clone())).await;
    let b = fixture.replica(Some(redis_client.clone())).await;
    let (worker_a, _) = a
        .connect(WORKER_BEARER, yocto_worker("a", ExecutionClass::Kvm))
        .await;
    let (worker_b, _) = b
        .connect(WORKER_BEARER, yocto_worker("b", ExecutionClass::Kvm))
        .await;
    let (left, right) = tokio::join!(scan(&a, &worker_a), scan(&b, &worker_b));
    left?;
    right?;
    let rows = [
        yocto_job(&fixture, jobs[0]).await?,
        yocto_job(&fixture, jobs[1]).await?,
    ];
    assert_eq!(
        rows.iter()
            .filter(|job| job.state == BuildJobState::Dispatched)
            .count(),
        1
    );
    let queued = rows
        .iter()
        .find(|job| job.state == BuildJobState::Scheduled)
        .unwrap();
    worker_b
        .send(Request::Heartbeat(Heartbeat::default()))
        .await?;
    timeout(DEADLINE, async {
        while redis_client.heartbeat("b").await?.is_none() {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let reaper = tokio::spawn(ubs_dispatcher::reaper::run(a.gateway.clone()));
    let wait_reason = || async {
        sqlx::query_scalar::<_, Option<String>>("SELECT wait_reason FROM build_jobs WHERE id = $1")
            .bind(queued.job.id.get())
            .fetch_one(fixture.db().pool())
            .await
    };
    let classified = timeout(DEADLINE, async {
        loop {
            if wait_reason().await?.as_deref() == Some("capacity") {
                return Ok::<_, anyhow::Error>(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    reaper.abort();
    let _ = reaper.await;
    classified??;
    let mut config = settings();
    config
        .yocto
        .domain_concurrency
        .overrides
        .insert("fixture-domain".into(), NonZeroU32::new(2).unwrap());
    let other = fixture.replica_with(fixture.db().clone(), config).await;
    let (mut worker, _) = other
        .connect(WORKER_BEARER, yocto_worker("override", ExecutionClass::Kvm))
        .await;
    let assignment = assign(&mut worker).await;
    assert_eq!(assignment.job_id, queued.job.id.get().cast_unsigned());
    let task = assignment.yocto_task.expect("typed assignment");
    assert_eq!(task.schema_version, 2);
    assert_eq!(task.check_disabled_units, task.units);
    assert_eq!(wait_reason().await?, None);
    drop((worker_a, worker_b, worker, a, b, other));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

fn diagnostics(job: &AssignJob, outcome: JobOutcome) -> CommitResultRequest {
    CommitResultRequest {
        outcome: outcome.into(),
        files: vec![ubs_proto::worker::v1::ResultFile {
            name: "logfile".into(),
            sha256: A.into(),
            md5: "0123456789abcdef0123456789abcdef".into(),
            size: 7,
        }],
        ..failed_result(job)
    }
}

async fn submit(
    replica: &Replica,
    job: &AssignJob,
    result: CommitResultRequest,
) -> Result<CommitResultStatus, tonic::Status> {
    let request = rpc_request(result, WORKER_BEARER, Some(&job.capability_token))
        .expect("valid RPC metadata");
    timeout(DEADLINE, replica.rpc().commit_result(request))
        .await
        .expect("commit replied in time")
        .map(|response| response.into_inner().status())
}

#[tokio::test]
async fn badhost_requeues_without_output_and_excludes_the_reporting_worker() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let redis = TestRedis::start().await;
    let cache = redis.redis();
    let composition = Composition::create(&fixture).await?;
    let id = composition
        .schedule_with(&fixture, 1, |_| true, |_| {})
        .await?[0];
    let replica = fixture.replica(Some(cache.clone())).await;
    let (mut worker, _) = replica
        .connect(WORKER_BEARER, yocto_worker("bad", ExecutionClass::Kvm))
        .await;
    let first = assign(&mut worker).await;
    let task = first.yocto_task.as_ref().expect("typed assignment");
    assert_eq!(task.schema_version, 2);
    assert_eq!(task.check_disabled_units, ["recipe:slot-0"]);
    started(&worker, &first).await?;
    worker
        .send(Request::JobProgress(JobProgress {
            sstate_hits: Some(3),
            sstate_queries: Some(5),
            ..progress_report(&first, 1)
        }))
        .await?;
    assert_eq!(
        wait_for_progress(cache, &first, 1).await?["sstate"]["hits"],
        3
    );
    for outcome in [JobOutcome::Succeeded, JobOutcome::Unchanged] {
        assert_eq!(
            submit(&replica, &first, diagnostics(&first, outcome))
                .await
                .unwrap_err()
                .code(),
            Code::InvalidArgument
        );
    }
    let badhost = diagnostics(&first, JobOutcome::Badhost);
    let mut with_meta = badhost.clone();
    with_meta.files.push(ubs_proto::worker::v1::ResultFile {
        name: "meta".into(),
        ..badhost.files[0].clone()
    });
    assert_eq!(
        submit(&replica, &first, with_meta)
            .await
            .unwrap_err()
            .code(),
        Code::InvalidArgument
    );
    assert_eq!(
        submit(&replica, &first, badhost.clone()).await?,
        CommitResultStatus::Accepted
    );
    assert_eq!(
        submit(&replica, &first, badhost).await?,
        CommitResultStatus::AlreadyCommitted
    );
    worker
        .send(Request::JobFinished(JobFinished {
            job_id: first.job_id,
            attempt: first.attempt,
            outcome: JobOutcome::Badhost.into(),
            committed: true,
        }))
        .await?;
    scan(&replica, &worker).await?;
    assert_eq!(
        yocto_job(&fixture, id).await?.state,
        BuildJobState::Scheduled
    );
    let (mut replacement, _) = replica
        .connect(WORKER_BEARER, yocto_worker("healthy", ExecutionClass::Kvm))
        .await;
    let next = assign(&mut replacement).await;
    assert_eq!(next.job_id, first.job_id);
    assert_eq!(next.attempt, first.attempt + 1);
    assert_eq!(next.yocto_task.as_ref(), Some(task));
    assert!(read_progress(cache, &next).await?.is_none());
    started(&replacement, &next).await?;
    replacement
        .send(Request::JobProgress(JobProgress {
            sstate_hits: Some(0),
            sstate_queries: Some(0),
            ..progress_report(&next, 1)
        }))
        .await?;
    assert_eq!(
        wait_for_progress(cache, &next, 1).await?["sstate"],
        json!({"hits": 0, "queries": 0})
    );
    let mut failed = diagnostics(&next, JobOutcome::Failed);
    failed.files.push(ubs_proto::worker::v1::ResultFile {
        name: "meta".into(),
        ..failed.files[0].clone()
    });
    assert_eq!(
        submit(&replica, &next, failed).await?,
        CommitResultStatus::Accepted
    );
    assert_eq!(yocto_job(&fixture, id).await?.state, BuildJobState::Failed);
    drop((worker, replacement, replica));
    redis.close().await;
    fixture.close().await;
    Ok(())
}

#[tokio::test]
async fn disk_eviction_retries_a_no_output_failure_and_records_telemetry() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let composition = Composition::create(&fixture).await?;
    composition
        .set_policy(
            &fixture,
            &ResourcePolicy {
                isolation_policy: Some(IsolationPolicy::Any),
                ..ResourcePolicy::default()
            },
        )
        .await?;
    let id = composition.schedule(&fixture, 1).await?[0];
    enable_enforce(&fixture).await?;
    let mut config = settings();
    config.sizing.pools.insert(
        "fixture".into(),
        serde_json::from_value(json!({"mode": "enforce", "enforce": ["disk", "jobs"]}))?,
    );
    let replica = fixture.replica_with(fixture.db().clone(), config).await;
    let mut profile = yocto_worker("evicted", ExecutionClass::Container);
    profile.hardware.as_mut().unwrap().jobs = 4;
    let (mut worker, _) = replica.connect(WORKER_BEARER, profile).await;
    ready(&worker).await?;
    let first = assigned(&mut worker).await;
    let mut result = diagnostics(&first, JobOutcome::Failed);
    result.telemetry = Some(ResourceTelemetry {
        disk_evictions: Some(1),
        main_wall_ms: Some(200),
        ..Default::default()
    });
    assert_eq!(
        submit(&replica, &first, result).await?,
        CommitResultStatus::Accepted
    );
    assert_eq!(
        yocto_job(&fixture, id).await?.state,
        BuildJobState::Scheduled
    );
    worker
        .send(Request::JobFinished(JobFinished {
            job_id: first.job_id,
            attempt: first.attempt,
            outcome: JobOutcome::Failed.into(),
            committed: true,
        }))
        .await?;
    ready(&worker).await?;
    let next = assigned(&mut worker).await;
    assert_eq!(next.job_id, first.job_id);
    assert_eq!(next.attempt, first.attempt + 1);
    let bytes = |job: &AssignJob| job.grant.as_ref().unwrap().charged.unwrap().disk_bytes;
    assert!(bytes(&next) > bytes(&first));
    let now = OffsetDateTime::now_utc();
    let mut conn = fixture.db().pool().acquire().await?;
    let stats = telemetry::pool_stats(
        &mut conn,
        now - time::Duration::minutes(1)..now + time::Duration::minutes(1),
    )
    .await?;
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].samples, 1);
    assert_eq!(stats[0].mode, SizingMode::Enforce);
    drop((conn, worker, replica));
    fixture.close().await;
    Ok(())
}
