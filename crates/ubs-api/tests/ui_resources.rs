//! Browser contracts for resource telemetry, visibility, and profile reset.

#[path = "support/source.rs"]
pub mod support;

use std::time::Duration;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use support::{ADMIN, BOB, SourceApi, TestResponse};
use ubs_backend::testing::TestRepoShard;
use ubs_db::{
    build::{
        SchedulerEpoch,
        jobs::{
            BuildJobRepository, BuildJobSelector, JobLease, MatchCursor, NewBuildJob,
            PgBuildJobQueue, PgBuildJobs,
        },
        meta::meta_md5,
        resolve_target,
    },
    dispatch::DispatchQueue as _,
    leader::LeaderElector,
};
use ubs_model::types::{
    BuildOutcome, ExecutionClass, FailureClass, FailureResolution, GrantRecord, Prpa,
    ResourceGrant, ResourceTelemetry, ResourceVector, RetryState,
};

const RESOURCES: &str =
    "/ui-api/v1/projects/Core/packages/app:debug/repositories/standard/x86_64/resources";
const PROFILE: &str =
    "/ui-api/v1/projects/Core/packages/app:debug/repositories/standard/x86_64/resources/profile";
const LEASE: Duration = Duration::from_secs(60);
const RETRY_REASON: &str = "Retry with a higher memory floor";

struct Browser {
    cookie: String,
    csrf: String,
}

impl Browser {
    async fn login(api: &SourceApi, token: &str) -> Self {
        let cookie = api.session(token).await;
        let session = get(api, "/ui-api/v1/session", &cookie).await;
        let csrf = session["csrf_token"].as_str().expect("CSRF token").into();
        Self { cookie, csrf }
    }

    async fn reset(&self, api: &SourceApi, csrf: Option<&str>) -> TestResponse {
        let mut request = Request::delete(PROFILE).header(header::COOKIE, &self.cookie);
        if let Some(csrf) = csrf {
            request = request.header("x-csrf-token", csrf);
        }
        api.send(request.body(Body::empty()).expect("reset request"))
            .await
    }
}

async fn get_reply(api: &SourceApi, path: &str, cookie: &str) -> TestResponse {
    api.send(
        Request::get(path)
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .expect("browser request"),
    )
    .await
}

async fn get(api: &SourceApi, path: &str, cookie: &str) -> Value {
    let reply = get_reply(api, path, cookie).await;
    reply.assert_status(StatusCode::OK);
    serde_json::from_slice(&reply.body).expect("response JSON")
}

fn problem(reply: &TestResponse, status: StatusCode) {
    reply.assert_status(status);
    assert_eq!(
        reply.headers[header::CONTENT_TYPE],
        "application/problem+json"
    );
}

async fn put_meta(api: &SourceApi, path: &str, xml: &str) {
    api.call(Method::PUT, path, Some(ADMIN), xml.to_owned())
        .await
        .assert_ok();
}

fn selector(prpa: &Prpa, worker: &str) -> BuildJobSelector {
    BuildJobSelector {
        worker_incarnation: None,
        arch: prpa.arch().clone(),
        host_arch: prpa.arch().clone(),
        session_id: format!("session-{worker}"),
    }
}

fn grant() -> GrantRecord {
    let actual = ResourceGrant {
        charged: ResourceVector {
            cpu_millis: 2_000,
            memory_bytes: 2 << 30,
            disk_bytes: 4 << 30,
        },
        jobs: 2,
        cpu_limit_millis: 3_000,
    };
    GrantRecord {
        attempt: -1, // The dispatcher stamps the actual attempt.
        pool: "default".into(),
        actual,
        recipe_type: "spec".into(),
        execution_class: ExecutionClass::Kvm,
    }
}

async fn finish(
    api: &SourceApi,
    lease: JobLease,
    outcome: &BuildOutcome,
    observations: ResourceTelemetry,
    resolution: Option<FailureResolution>,
) {
    let mut tx = api.db().pool().begin().await.expect("begin result commit");
    PgBuildJobs
        .commit_result_with_telemetry(&mut tx, lease, outcome, &[], Some(observations), resolution)
        .await
        .expect("commit observations with fenced result");
    tx.commit().await.expect("publish attempt telemetry");
}

#[tokio::test]
async fn project_readers_see_actual_grants_retries_and_observations_but_not_worker_ids() {
    let api = SourceApi::start().await;
    let repo = TestRepoShard::start(api.db()).await;
    let admin = Browser::login(&api, ADMIN).await;
    let bob = Browser::login(&api, BOB).await;
    put_meta(
        &api,
        "/source/Core/_meta",
        r#"<project><repository name="standard"><arch>x86_64</arch></repository></project>"#,
    )
    .await;
    put_meta(&api, "/source/Core/app/_meta", "<package/>").await;

    let empty = get(&api, RESOURCES, &bob.cookie).await;
    assert_eq!(
        empty,
        json!({"profile": null, "current": null, "resource_retries": null, "builds": []})
    );
    let prpa: Prpa = "Core/standard/x86_64".parse().expect("build target");
    let elector = LeaderElector::new(api.db());
    let scheduler = elector
        .acquire(&SchedulerEpoch::election_name(prpa.arch()), "resources")
        .await
        .expect("acquire scheduler leadership")
        .expect("scheduler elected");
    let epoch = SchedulerEpoch {
        arch: prpa.arch().clone(),
        epoch: scheduler.epoch(),
    };
    let mut tx = api.db().pool().begin().await.expect("begin scheduling");
    let target = resolve_target(&mut tx, &prpa)
        .await
        .expect("resolve target")
        .expect("configured target");
    let job = PgBuildJobs
        .create(
            &mut tx,
            &epoch,
            NewBuildJob {
                recipe_type: None,
                recipe_max_jobs: None,
                target: &target,
                package_name: &"app:debug".parse().expect("package flavor"),
                job_name: "app:debug-1",
                srcmd5: &"0123456789abcdef0123456789abcdef"
                    .parse()
                    .expect("source checksum"),
                meta: "",
                meta_md5: &meta_md5(""),
                verifymd5: None,
                rev: None,
                versrel: "1-1",
                bcnt: 1,
                reason: None,
                buildinfo: "<buildinfo/>",
                sign: false,
                dispatch_score: 0.0,
            },
        )
        .await
        .expect("schedule flavor");
    tx.commit().await.expect("publish scheduled job");

    sqlx::query("UPDATE build_jobs SET wait_reason = 'capacity' WHERE id = $1")
        .bind(job.get())
        .execute(api.db().pool())
        .await
        .expect("record matching rejection");
    let waiting = get(&api, RESOURCES, &bob.cookie).await;
    assert_eq!(waiting["current"]["state"], "scheduled");
    assert_eq!(waiting["current"]["wait_reason"], "capacity");
    assert_eq!(waiting["current"].get("grant"), Some(&Value::Null));

    let queue = PgBuildJobQueue::new(api.db());
    let first = queue
        .claim_priced(
            &selector(&prpa, "worker-one"),
            LEASE,
            "worker-one",
            &mut MatchCursor::default(),
            |_| Some((job, grant())),
        )
        .await
        .expect("priced claim")
        .expect("first attempt")
        .item
        .lease;
    let mut tx = api.db().pool().begin().await.expect("begin build start");
    PgBuildJobs
        .mark_started(&mut tx, first)
        .await
        .expect("report running build");
    tx.commit().await.expect("publish running build");
    let running = get(&api, RESOURCES, &admin.cookie).await;
    assert_eq!(running["current"]["attempt"], 1);
    assert_eq!(running["current"]["worker_id"], "worker-one");
    assert_eq!(running["current"]["grant"]["jobs"], 2);
    let public = get(&api, RESOURCES, &bob.cookie).await;
    assert!(public["current"].get("worker_id").is_none());
    assert_eq!(public["current"]["grant"], running["current"]["grant"]);

    finish(
        &api,
        first,
        &BuildOutcome::Failed,
        ResourceTelemetry {
            failure_class: Some(FailureClass::MemoryStrong),
            ..ResourceTelemetry::default()
        },
        Some(FailureResolution::Retry {
            state: RetryState {
                resource_retries: 1,
            },
            floor: ResourceVector {
                memory_bytes: 3 << 30,
                ..grant().actual.charged
            },
            reason: RETRY_REASON.into(),
        }),
    )
    .await;
    let queued_retry = get(&api, RESOURCES, &bob.cookie).await;
    assert_eq!(queued_retry["resource_retries"], 1);
    assert_eq!(queued_retry["current"]["state"], "scheduled");
    assert_eq!(queued_retry["current"].get("grant"), Some(&Value::Null));
    assert_eq!(queued_retry["builds"][0]["resolution_reason"], RETRY_REASON);
    let second = queue
        .claim(&selector(&prpa, "worker-two"), 1, LEASE, "worker-two")
        .await
        .expect("unpriced retry claim")
        .pop()
        .expect("second attempt")
        .item
        .lease;
    let retry = get(&api, RESOURCES, &admin.cookie).await;
    assert_eq!(retry["current"]["job_id"], job.get());
    assert_eq!(retry["current"]["attempt"], 2);
    assert_eq!(retry["current"]["worker_id"], "worker-two");
    assert_eq!(retry["current"].get("grant"), Some(&Value::Null));
    finish(
        &api,
        second,
        &BuildOutcome::Succeeded,
        ResourceTelemetry {
            recipe_type: Some("spec".into()),
            execution_class: Some(ExecutionClass::Kvm),
            disk_peak: Some(4 << 30),
            oom_kills: Some(0),
            ..ResourceTelemetry::default()
        },
        None,
    )
    .await;

    let before = get(&api, RESOURCES, &admin.cookie).await;
    assert_eq!(
        before["profile"],
        json!({"memory_peak": null, "disk_peak": 4_u64 << 30})
    );
    assert_eq!(before.get("current"), Some(&Value::Null));
    assert_eq!(before["resource_retries"], 1);
    let [newest, first] = before["builds"]
        .as_array()
        .expect("builds array")
        .as_slice()
    else {
        panic!("expected two attempts for the same job: {before}");
    };
    assert_eq!(newest["job_id"], job.get());
    assert_eq!(first["job_id"], job.get());
    assert_eq!(newest["attempt"], 2);
    assert_eq!(newest["outcome"], "succeeded");
    assert_eq!(newest.get("failure_class"), Some(&Value::Null));
    assert_eq!(newest["worker_id"], "worker-two");
    assert_eq!(newest["oom_kills"], 0);
    assert_eq!(newest.get("memory_peak"), Some(&Value::Null));
    assert_eq!(newest.get("main_wall_ms"), Some(&Value::Null));
    assert_eq!(newest.get("grant"), Some(&Value::Null));
    assert_eq!(first["attempt"], 1);
    assert_eq!(first["outcome"], "failed");
    assert_eq!(first["failure_class"], "memory_strong");
    assert_eq!(first["resolution_reason"], RETRY_REASON);
    assert_eq!(first["worker_id"], "worker-one");
    assert_eq!(first["grant"]["jobs"], 2);

    let open = get(&api, &format!("{RESOURCES}?limit=1"), &bob.cookie).await;
    assert_eq!(open["builds"].as_array().expect("limited builds").len(), 1);
    assert!(open["builds"][0].get("worker_id").is_none());
    put_meta(
        &api,
        "/source/Core/app/_meta",
        "<package><sourceaccess><disable/></sourceaccess></package>",
    )
    .await;
    let protected = get(&api, RESOURCES, &bob.cookie).await;
    for attempt in protected["builds"].as_array().expect("builds array") {
        assert!(attempt.get("worker_id").is_none());
    }
    assert_eq!(protected["profile"], before["profile"]);
    assert_eq!(protected["builds"][1]["resolution_reason"], RETRY_REASON);
    assert_eq!(protected["builds"][1]["grant"], first["grant"]);
    assert_eq!(get(&api, RESOURCES, &admin.cookie).await, before);
    assert_eq!(
        get(&api, &RESOURCES.replace("app:debug", "app"), &admin.cookie).await,
        empty,
        "resource identities include the multibuild flavor"
    );

    problem(
        &bob.reset(&api, Some(&bob.csrf)).await,
        StatusCode::FORBIDDEN,
    );
    problem(&admin.reset(&api, None).await, StatusCode::FORBIDDEN);
    assert_eq!(get(&api, RESOURCES, &admin.cookie).await, before);
    for _ in 0..2 {
        let reset = admin.reset(&api, Some(&admin.csrf)).await;
        reset.assert_status(StatusCode::NO_CONTENT);
        assert!(reset.body.is_empty());
        let after = get(&api, RESOURCES, &admin.cookie).await;
        assert_eq!(after.get("profile"), Some(&Value::Null));
        assert_eq!(after["builds"], before["builds"]);
    }
    drop((scheduler, repo));
    api.close().await;
}

#[tokio::test]
async fn resource_limits_and_target_validation_do_not_disclose_hidden_projects() {
    let api = SourceApi::start().await;
    let bob = Browser::login(&api, BOB).await;
    put_meta(
        &api,
        "/source/Core/_meta",
        r#"<project><repository name="standard"><arch>x86_64</arch></repository></project>"#,
    )
    .await;
    put_meta(&api, "/source/Core/app/_meta", "<package/>").await;
    for limit in ["0", "101", "-1", "invalid"] {
        problem(
            &get_reply(&api, &format!("{RESOURCES}?limit={limit}"), &bob.cookie).await,
            StatusCode::BAD_REQUEST,
        );
    }
    get(&api, &format!("{RESOURCES}?limit=100"), &bob.cookie).await;
    for invalid in [
        RESOURCES.replace("standard", "missing"),
        RESOURCES.replace("x86_64", "aarch64"),
        RESOURCES.replace("app:debug", "missing"),
    ] {
        problem(
            &get_reply(&api, &invalid, &bob.cookie).await,
            StatusCode::NOT_FOUND,
        );
    }
    let hidden = RESOURCES.replace("Core", "Secret");
    let nonexistent = get_reply(&api, &hidden, &bob.cookie).await;
    problem(&nonexistent, StatusCode::NOT_FOUND);
    put_meta(
        &api,
        "/source/Secret/_meta",
        r#"<project><access><disable/></access><repository name="standard"><arch>x86_64</arch></repository></project>"#,
    )
    .await;
    put_meta(&api, "/source/Secret/app/_meta", "<package/>").await;
    let invisible = get_reply(&api, &hidden, &bob.cookie).await;
    problem(&invisible, StatusCode::NOT_FOUND);
    assert_eq!(invisible.body, nonexistent.body);
    api.close().await;
}
