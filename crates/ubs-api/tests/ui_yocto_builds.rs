#[path = "support/source.rs"]
pub mod support;
#[path = "support/ui_builds.rs"]
pub mod ui_builds;
pub use support::ui_session;

use std::{num::NonZeroU16, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::{PgPool, PgTransaction};
use support::{ADMIN, BOB, SourceApi};
use time::OffsetDateTime;
use ubs_api::SseOptions;
use ubs_backend::Backend;
use ubs_db::{
    build::{
        SchedulerEpoch, Target,
        jobs::{JobLease, PgBuildJobs, YoctoCommit},
    },
    redis::Redis,
    testing::{TestRedis, yocto_execution},
    yocto::{
        domains,
        plans::{self, PlanIndex},
        projects,
        results::{self, YoctoAppliedUnit, YoctoImportStart, YoctoResultState, YoctoWaveJob},
        tasks,
    },
};
use ubs_model::{
    types::{BuildOutcome, JobId},
    yocto::{
        YoctoBuildOutput, YoctoExecution, YoctoJobMode, YoctoJobSpec, YoctoPackageKind,
        YoctoPlanUnit, YoctoSchemaVersion, YoctoUnitResult, YoctoUnitStatus,
    },
};
use ui_builds::Events;

const BUILD: &str = "/ui-api/v1/projects/Assembly/yocto/builds/standard/x86_64";
const EVENTS: &str = "/ui-api/v1/projects/Assembly/yocto/builds/standard/x86_64/events";
const DELIVERY_BUILD: &str = "/ui-api/v1/projects/Delivery/yocto/builds/standard/x86_64";
const DELIVERY_EVENTS: &str = "/ui-api/v1/projects/Delivery/yocto/builds/standard/x86_64/events";
const RECIPE: &str = "linux:native";
const OTHER: &str = "image";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

async fn meta(api: &SourceApi, name: &str, inner: &str) {
    api.call(
        Method::PUT,
        &format!("/source/{name}/_meta"),
        Some(ADMIN),
        format!("<project>{inner}</project>"),
    )
    .await
    .assert_ok();
}

async fn role(api: &SourceApi, name: &str, role: &str) {
    api.call(
        Method::POST,
        &format!("/source/{name}/_yocto?cmd=setrole&role={role}"),
        Some(ADMIN),
        "",
    )
    .await
    .assert_ok();
}

async fn seed_inputs(api: &SourceApi) -> Result<Value> {
    for (project, kind) in [("Tool", "bitbake"), ("Base", "layer")] {
        meta(api, project, "").await;
        role(api, project, kind).await;
    }
    let mut tx = api.db().pool().begin().await?;
    let domain = domains::create_domain(&mut tx, "progress-fixture", None).await?;
    let mut context_source = Vec::new();
    for name in ["Tool", "Base"] {
        let snapshot: i64 = sqlx::query_scalar(
            "INSERT INTO yocto_layer_snapshots (project_id, commit_sha, subdir, manifest_sha256)
             SELECT id, $2, '', repeat('a', 64) FROM projects WHERE name = $1 RETURNING id",
        )
        .bind(name)
        .bind(COMMIT)
        .fetch_one(&mut *tx)
        .await?;
        context_source.push(json!({"project": name, "snapshot_id": snapshot, "commit": COMMIT}));
    }
    sqlx::query(
        "INSERT INTO leader_epochs (name, epoch, holder, acquired_at)
         VALUES ($1, 1, 'progress-test', clock_timestamp())",
    )
    .bind(SchedulerEpoch::election_name(&"x86_64".parse()?))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!({
        "schema_version": 1,
        "domain_id": domain.id,
        "release": "scarthgap",
        "executor_image": format!("sha256:{}", "a".repeat(64)),
        "bitbake": &context_source[0],
        "core_project": "Base",
        "core_snapshot": &context_source[1],
        "layers": [],
        "machine": "qemux86",
        "distro": "poky",
        "config_rev": 1,
        "local_conf": "",
        "revisions": {}
    }))
}

async fn seed_target(
    api: &SourceApi,
    project: &str,
    mut inputs: Value,
    unit: &YoctoPlanUnit,
    bitbake_target: &str,
) -> Result<(Target, i64, i64, YoctoExecution)> {
    meta(
        api,
        project,
        r#"<repository name="standard"><arch>x86_64</arch></repository>"#,
    )
    .await;
    role(api, project, "composition").await;
    let mut tx = api.db().pool().begin().await?;
    let (project_id, repository_id) = sqlx::query_as(
        "SELECT p.id, r.id FROM projects p JOIN repositories r ON r.project_id = p.id
         WHERE p.name = $1 AND r.name = 'standard'",
    )
    .bind(project)
    .fetch_one(&mut *tx)
    .await?;
    let target = Target {
        repository_id,
        arch: "x86_64".parse()?,
    };
    let domain = inputs["domain_id"].as_i64().context("fixture domain")?;
    projects::set_domain(&mut tx, project_id, Some(domain)).await?;
    inputs["targets"] = json!([bitbake_target]);
    let mut execution = yocto_execution();
    execution.context_digest = "b".repeat(64).parse()?;
    execution.bitbake = serde_json::from_value(inputs["bitbake"].clone())?;
    execution.core_project = Some("Base".parse()?);
    execution.machine = "qemux86".into();
    execution.targets = vec![bitbake_target.into()];
    execution.domain_chain = vec![domain];
    let context =
        tasks::store_context(&mut tx, &target, &execution.context_digest, &inputs).await?;
    let plan = install(&mut tx, &target, context, unit).await?;
    tx.commit().await?;
    Ok((target, plan, context, execution))
}

async fn install(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    context: i64,
    unit: &YoctoPlanUnit,
) -> Result<i64> {
    let generation = plans::request(tx, target).await?;
    let epoch = epoch(target);
    let task = plans::start_plan(tx, &epoch, target, generation, context, NonZeroU16::MIN)
        .await?
        .context("start requested plan")?;
    let artifact = "c".repeat(64).parse()?;
    support::complete_yocto_plan(
        tx,
        &epoch,
        target,
        task,
        PlanIndex {
            blob_sha256: &artifact,
            units: std::slice::from_ref(unit),
        },
        &json!({}),
    )
    .await
}

fn plan_unit(name: &str, pn: &str, path: &str) -> Result<YoctoPlanUnit> {
    Ok(YoctoPlanUnit {
        unit: name.parse()?,
        pn: pn.into(),
        kind: YoctoPackageKind::Recipe,
        layer: "Base".parse()?,
        recipe_path: path.parse()?,
        appends: Vec::new(),
        signature: "e".repeat(64).parse()?,
        dependencies: Vec::new(),
        missing_sstate: Vec::new(),
        sstate: Default::default(),
        pr_series: Vec::new(),
        downloads: Vec::new(),
        skip_reason: None,
        reason: None,
    })
}

fn epoch(target: &Target) -> SchedulerEpoch {
    SchedulerEpoch {
        arch: target.arch.clone(),
        epoch: 1,
    }
}

async fn enqueue(
    pool: &PgPool,
    target: &Target,
    plan_id: i64,
    unit: &YoctoPlanUnit,
    execution: YoctoExecution,
) -> Result<JobId> {
    let spec = YoctoJobSpec {
        version: YoctoSchemaVersion::V1,
        plan_id,
        mode: YoctoJobMode::Batch,
        mode_reason: None,
        execution: Some(execution),
        inputs: Vec::new(),
        ignore_sstate: Vec::new(),
        check_policy: Default::default(),
    };
    let mut tx = pool.begin().await?;
    let jobs = results::enqueue_wave(
        &mut tx,
        &epoch(target),
        target,
        &spec,
        &[YoctoWaveJob {
            job_name: "progress",
            units: std::slice::from_ref(&unit.unit),
            dispatch_score: 0.0,
        }],
    )
    .await?;
    tx.commit().await?;
    Ok(jobs[0])
}

async fn dispatch(pool: &PgPool, job: JobId) -> Result<JobLease> {
    let (attempt, lease): (i32, i64) = sqlx::query_as(
        "UPDATE build_jobs SET state = 'dispatched', attempt = attempt + 1,
             lease_id = nextval('build_job_lease_seq'), session_id = 'private-session',
             lease_expires_at = clock_timestamp() + interval '1 hour',
             worker_id = 'private-worker', host_arch = arch
         WHERE id = $1 AND state = 'scheduled' RETURNING attempt, lease_id",
    )
    .bind(job.get())
    .fetch_one(pool)
    .await?;
    Ok(JobLease::from_wire(
        job.get().try_into()?,
        attempt.try_into()?,
        lease.try_into()?,
    )?)
}

async fn put(
    redis: &Redis,
    lease: JobLease,
    unit: &str,
    sequence: u64,
    hits: u64,
    queries: u64,
) -> Result<()> {
    let now: i64 = OffsetDateTime::now_utc()
        .unix_timestamp_nanos()
        .div_euclid(1_000_000)
        .try_into()?;
    let sample = serde_json::to_vec(&json!({
        "unit": unit,
        "sequence": sequence,
        "completed": sequence,
        "total": 100,
        "sampled_at_ms": now,
        "expires_at_ms": now + 30_000,
        "sstate": { "hits": hits, "queries": queries }
    }))?;
    let key = format!(
        "{}:{}:{}",
        lease.job.id,
        lease.job.attempt.get(),
        lease.lease_id.get()
    );
    redis
        .put_cache("yocto-progress", 1, &key, &sample, Duration::from_secs(30))
        .await?;
    Ok(())
}

fn get(path: &str, cookie: &str) -> Request<Body> {
    Request::get(path)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .expect("GET request")
}

async fn snapshot(api: &SourceApi, path: &str, cookie: &str) -> Result<Value> {
    let response = api.send(get(path, cookie)).await;
    response.assert_status(StatusCode::OK);
    assert_eq!(response.headers[header::CACHE_CONTROL], "no-store");
    Ok(serde_json::from_slice(&response.body)?)
}

async fn event(feed: &mut Events) -> Value {
    let event = feed.next("snapshot").await;
    assert!(event.id.is_empty(), "progress is not replayable");
    event.data
}

#[tokio::test]
async fn progress_is_lossy_and_fenced_by_the_current_pg_attempt() -> Result<()> {
    let cache = TestRedis::start().await;
    let redis = cache.redis();
    let api = SourceApi::configured(Some("http://repo.example.test"), |api, db| {
        let backend = Backend::connect(db.clone(), "unused")
            .expect("connect build backend")
            .with_redis(redis.clone());
        api.with_worker_components(Arc::new(backend))
            .with_sse_options(SseOptions {
                poll_interval: Duration::from_millis(30),
                ..SseOptions::default()
            })
    })
    .await;
    let cookie = api.session(BOB).await;
    let inputs = seed_inputs(&api).await?;
    let recipe = plan_unit(RECIPE, "linux", "recipes/linux.bb")?;
    let image_unit = plan_unit(OTHER, "image", "recipes/image.bb")?;
    let (target, plan, context, execution) =
        seed_target(&api, "Assembly", inputs.clone(), &recipe, "linux-native").await?;
    let (delivery, delivery_plan, _, delivery_execution) =
        seed_target(&api, "Delivery", inputs, &image_unit, "image").await?;
    let pool = api.db().pool();
    let idle = snapshot(&api, BUILD, &cookie).await?;
    assert_eq!(
        idle,
        json!({
            "plan_id": plan, "generation": 1, "dispatched": false, "jobs": [], "cache": null
        })
    );
    let job = enqueue(pool, &target, plan, &recipe, execution).await?;
    let delivery_job = enqueue(
        pool,
        &delivery,
        delivery_plan,
        &image_unit,
        delivery_execution,
    )
    .await?;
    let linux = dispatch(pool, job).await?;
    let image = dispatch(pool, delivery_job).await?;
    let cold = snapshot(&api, BUILD, &cookie).await?;
    assert_eq!(cold["jobs"][0]["state"], "dispatched");
    assert!(cold["jobs"][0]["progress"].is_null());
    assert!(cold["cache"].is_null());
    api.send(get(&format!("{BUILD}?plan={delivery_plan}"), &cookie))
        .await
        .assert_status(StatusCode::NOT_FOUND);

    // An exact lease alone does not authorize a different unit. Zero
    // denominators are not reported as 0% cache effectiveness.
    put(redis, linux, RECIPE, 1, 0, 0).await?;
    put(redis, image, RECIPE, 1, 4, 4).await?;
    let zero = snapshot(&api, BUILD, &cookie).await?;
    assert_eq!(zero["jobs"][0]["progress"]["unit"], RECIPE);
    assert!(zero["cache"].is_null());
    let wrong_unit = snapshot(&api, DELIVERY_BUILD, &cookie).await?;
    assert_eq!(wrong_unit["jobs"][0]["job_id"], delivery_job.get());
    assert!(wrong_unit["jobs"][0]["progress"].is_null());
    assert!(wrong_unit["cache"].is_null());

    put(redis, linux, RECIPE, 5, 1, 2).await?;
    put(redis, image, OTHER, 2, 1, 8).await?;
    let mut feed = Events::new(api.send_raw(get(EVENTS, &cookie)).await);
    let warm = event(&mut feed).await;
    assert_eq!(
        warm["cache"],
        json!({"hits": 1, "queries": 2, "ratio": 0.5})
    );
    assert_eq!(
        warm["jobs"],
        json!([{
            "job_id": job.get(), "attempt": 1, "state": "dispatched", "cancel_requested": false,
            "progress": {"unit": RECIPE, "sequence": 5, "completed": 5, "total": 100}
        }])
    );
    let mut delivery_feed = Events::new(api.send_raw(get(DELIVERY_EVENTS, &cookie)).await);
    let delivery_warm = event(&mut delivery_feed).await;
    assert_eq!(delivery_warm["plan_id"], delivery_plan);
    assert_eq!(delivery_warm["jobs"][0]["progress"]["unit"], OTHER);
    assert_eq!(
        delivery_warm["cache"],
        json!({"hits": 1, "queries": 8, "ratio": 0.125})
    );

    // An unowned unit hides progress without updating the stream's last
    // accepted sequence. The next out-of-order sample must restore that
    // accepted sample, not its older counters.
    put(redis, linux, OTHER, 6, 2, 2).await?;
    let rejected = event(&mut feed).await;
    assert!(rejected["jobs"][0]["progress"].is_null());
    assert!(rejected["cache"].is_null());
    put(redis, linux, RECIPE, 4, 2, 2).await?;
    assert_eq!(event(&mut feed).await, warm);
    drop(feed);

    put(redis, linux, RECIPE, 6, 2, 2).await?;
    put(redis, linux, RECIPE, 7, 2, 2).await?;
    let mut feed = Events::new(api.send_raw(get(EVENTS, &cookie)).await);
    assert_eq!(event(&mut feed).await["jobs"][0]["progress"]["sequence"], 7);

    // A retry with no Redis entry must not inherit counters or sequence.
    sqlx::query(
        "UPDATE build_jobs SET state = 'scheduled', lease_id = NULL, session_id = NULL,
             lease_expires_at = NULL, worker_id = NULL, host_arch = NULL WHERE id = $1",
    )
    .bind(job.get())
    .execute(pool)
    .await?;
    let retry = dispatch(pool, job).await?;
    let retried = event(&mut feed).await;
    assert_eq!(retried["jobs"][0]["job_id"], job.get());
    assert_eq!(retried["jobs"][0]["attempt"], 2);
    assert_eq!(retried["jobs"][0]["state"], "dispatched");
    assert!(retried["jobs"][0]["progress"].is_null());
    assert!(retried["cache"].is_null());
    put(redis, retry, RECIPE, 1, 0, 1).await?;
    assert_eq!(event(&mut feed).await["jobs"][0]["progress"]["sequence"], 1);

    sqlx::query(
        "UPDATE build_jobs SET cancel_mode = 'kill', cancel_requested_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(delivery_job.get())
    .execute(pool)
    .await?;
    let cancelling = event(&mut delivery_feed).await;
    assert_eq!(cancelling["jobs"][0]["cancel_requested"], true);
    assert!(cancelling["jobs"][0]["progress"].is_null());
    assert!(cancelling["cache"].is_null());
    assert_eq!(
        snapshot(&api, BUILD, &cookie).await?["cache"],
        json!({"hits": 0, "queries": 1, "ratio": 0.0})
    );
    drop(delivery_feed);

    let mut tx = pool.begin().await?;
    let shard = sqlx::query_scalar("SELECT repo_shard_id FROM build_jobs WHERE id = $1")
        .bind(job.get())
        .fetch_one(&mut *tx)
        .await?;
    let report = YoctoBuildOutput {
        schema_version: YoctoSchemaVersion::V1,
        units: vec![YoctoUnitResult {
            unit: recipe.unit.clone(),
            status: YoctoUnitStatus::Succeeded {
                actual_signature: recipe.signature.clone(),
            },
        }],
        artifacts: Vec::new(),
    };
    PgBuildJobs
        .commit_yocto_result(
            &mut tx,
            shard,
            retry,
            YoctoCommit {
                outcome: &BuildOutcome::Succeeded,
                manifest: &[],
                output: Some(&report),
                telemetry: None,
                resolution: None,
            },
        )
        .await?;
    tx.commit().await?;
    let mut tx = pool.begin().await?;
    let YoctoImportStart::Pending(import) =
        results::begin_import(&mut tx, shard, &target, retry.job, retry.lease_id, &report).await?
    else {
        anyhow::bail!("expected pending import of the retried batch");
    };
    import
        .apply(
            &[YoctoAppliedUnit {
                unit: recipe.unit.clone(),
                state: YoctoResultState::Succeeded,
                actual_signature: Some(recipe.signature.clone()),
                details: None,
            }],
            &[],
        )
        .await?;
    tx.commit().await?;
    let finished = event(&mut feed).await;
    assert_eq!(finished["jobs"][0]["attempt"], 2);
    assert_eq!(finished["jobs"][0]["state"], "done");
    assert!(finished["jobs"][0]["progress"].is_null());
    assert!(finished["cache"].is_null(), "Redis still holds the sample");

    let mut tx = pool.begin().await?;
    let next_plan = install(&mut tx, &target, context, &recipe).await?;
    tx.commit().await?;
    let switched = event(&mut feed).await;
    assert_eq!(switched["plan_id"], next_plan);
    assert_eq!(switched["jobs"], json!([]));
    assert!(switched["cache"].is_null());
    let historical = api
        .send(get(&format!("{BUILD}?plan={plan}"), &cookie))
        .await;
    historical.assert_status(StatusCode::OK);
    assert_eq!(serde_json::from_slice::<Value>(&historical.body)?, finished);
    drop(feed);
    api.close().await;
    Ok(())
}

#[tokio::test]
async fn an_idle_stream_closes_when_its_frozen_source_becomes_protected() -> Result<()> {
    let api = SourceApi::configured(Some("http://repo.example.test"), |api, _| {
        api.with_sse_options(SseOptions {
            poll_interval: Duration::from_millis(30),
            ..SseOptions::default()
        })
    })
    .await;
    let cookie = api.session(BOB).await;
    let inputs = seed_inputs(&api).await?;
    let recipe = plan_unit(RECIPE, "linux", "recipes/linux.bb")?;
    let (target, plan, _, execution) =
        seed_target(&api, "Assembly", inputs, &recipe, "linux-native").await?;
    let job = enqueue(api.db().pool(), &target, plan, &recipe, execution).await?;
    dispatch(api.db().pool(), job).await?;
    let mut feed = Events::new(api.send_raw(get(EVENTS, &cookie)).await);
    let no_cache = event(&mut feed).await;
    assert_eq!(no_cache["plan_id"], plan);
    assert_eq!(no_cache["jobs"][0]["state"], "dispatched");
    assert!(no_cache["jobs"][0]["progress"].is_null());
    assert!(no_cache["cache"].is_null());

    meta(
        &api,
        "Base",
        r#"<sourceaccess><disable/></sourceaccess><repository name="layer"/>"#,
    )
    .await;
    feed.closed().await;
    for path in [BUILD, EVENTS] {
        api.send(get(path, &cookie))
            .await
            .assert_status(StatusCode::FORBIDDEN);
    }
    api.close().await;
    Ok(())
}
