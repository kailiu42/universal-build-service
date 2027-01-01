//! Browser contracts for live pool capacity and in-flight charges.

#[path = "support/source.rs"]
pub mod support;
#[path = "support/workers.rs"]
mod workers;

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::types::Json;
use support::{ADMIN, BOB, SourceApi, TestResponse};
use ubs_db::build::workers::WorkerHardware;
use ubs_model::{
    types::{ExecutionClass, GrantRecord, ResourceGrant, ResourceVector},
    xml::{self, WorkerStatus},
};
use workers::Workers;

const POOLS: &str = "/ui-api/v1/resource-pools";
const PROJECT: &str = "Private:PoolProject";
const PACKAGE: &str = "private-pool-package";
const GIB: u64 = 1 << 30;

async fn get(api: &SourceApi, path: &str, cookie: Option<&str>) -> TestResponse {
    let mut request = Request::get(path);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    api.send(request.body(Body::empty()).expect("browser request"))
        .await
}

fn body(reply: &TestResponse) -> Value {
    serde_json::from_slice(&reply.body).expect("JSON response")
}

async fn get_json(api: &SourceApi, path: &str, cookie: &str) -> Value {
    let reply = get(api, path, Some(cookie)).await;
    reply.assert_status(StatusCode::OK);
    body(&reply)
}

fn problem(reply: &TestResponse, status: StatusCode) {
    reply.assert_status(status);
    assert_eq!(
        reply.headers[header::CONTENT_TYPE],
        "application/problem+json"
    );
    assert_eq!(body(reply)["status"], status.as_u16());
}

fn assert_private(response: &Value) {
    let serialized = response.to_string();
    for private in [PROJECT, PACKAGE, "private-worker-"] {
        assert!(!serialized.contains(private), "response exposed {private}");
    }
}

#[tokio::test]
async fn live_pool_capacity_requires_an_admin_session() {
    let api = SourceApi::configured(None, |api, _| {
        api.with_workers(Arc::new(Workers(
            xml::from_str("<workerstatus/>").expect("empty worker snapshot"),
        )))
    })
    .await;
    let admin = api.session(ADMIN).await;
    let bob = api.session(BOB).await;

    problem(&get(&api, POOLS, None).await, StatusCode::UNAUTHORIZED);
    problem(&get(&api, POOLS, Some(&bob)).await, StatusCode::FORBIDDEN);
    get(&api, POOLS, Some(&admin))
        .await
        .assert_status(StatusCode::OK);
    api.close().await;
}

async fn seed_target(api: &SourceApi) -> i64 {
    api.call(
        Method::PUT,
        &format!("/source/{PROJECT}/_meta"),
        Some(ADMIN),
        r#"<project><access><disable/></access><repository name="standard"><arch>x86_64</arch></repository></project>"#,
    )
    .await
    .assert_ok();
    api.call(
        Method::PUT,
        &format!("/source/{PROJECT}/{PACKAGE}/_meta"),
        Some(ADMIN),
        "<package/>",
    )
    .await
    .assert_ok();
    sqlx::query_scalar(
        "SELECT r.id FROM repositories r JOIN projects p ON p.id = r.project_id
         WHERE p.name = $1 AND r.name = 'standard'",
    )
    .bind(PROJECT)
    .fetch_one(api.db().pool())
    .await
    .expect("find fixture repository")
}

fn worker_snapshot() -> WorkerStatus {
    xml::from_str(&format!(
        r#"<workerstatus clients="8">
        <building workerid="private-worker-vm" hostarch="x86_64" arch="x86_64" starttime="11" project="{PROJECT}" repository="standard" package="{PACKAGE}"/>
        <building workerid="private-worker-down" hostarch="x86_64" arch="x86_64" starttime="12" project="{PROJECT}" repository="standard" package="{PACKAGE}"/>
        <down workerid="private-worker-down" hostarch="x86_64"/>
        <idle workerid="private-worker-peer" hostarch="x86_64"/>
        <idle workerid="private-worker-disabled" hostarch="x86_64"/>
        <idle workerid="private-worker-unpriced" hostarch="x86_64"/>
        <idle workerid="private-worker-known" hostarch="x86_64"/>
        <idle workerid="private-worker-unknown" hostarch="x86_64"/>
        <idle workerid="private-worker-idle" hostarch="x86_64"/>
    </workerstatus>"#
    ))
    .expect("worker snapshot")
}

fn assigned_grant(cpu_millis: u64, memory_bytes: u64, disk_bytes: u64) -> GrantRecord {
    GrantRecord {
        attempt: 1,
        // Capacity uses current registration rather than the pool at dispatch.
        pool: "pool-at-dispatch".into(),
        actual: ResourceGrant {
            charged: ResourceVector {
                cpu_millis,
                memory_bytes,
                disk_bytes,
            },
            jobs: 1,
            cpu_limit_millis: cpu_millis,
        },
        recipe_type: "spec".into(),
        execution_class: ExecutionClass::Kvm,
    }
}

async fn seed_in_flight(api: &SourceApi, repository: i64) {
    let hardware = WorkerHardware {
        processors: 4,
        jobs: 4,
        memory: 4 * GIB,
        disk: 8 * GIB,
        ..WorkerHardware::default()
    };
    sqlx::query(
        "INSERT INTO workers (worker_id, auth_subject, pool, host_arch, build_arches, hardware,
                              sandbox, host_labels, worker_version, protocol_revision, slots,
                              disabled_at)
         SELECT 'private-worker-' || name, 'fixture', pool, 'x86_64', ARRAY['x86_64'],
                CASE WHEN name <> 'unknown' THEN $1::jsonb END,
                sandbox, '{}', 'test', 2, slots,
                CASE WHEN name = 'disabled' THEN statement_timestamp() END
         FROM (VALUES
             ('idle',     'z-idle',     'podman', 3),
             ('vm',       'a-mixed',    'kvm',    2),
             ('peer',     'a-mixed',    'podman', 3),
             ('disabled', 'a-mixed',    'kvm',    1),
             ('unpriced', 'b-unpriced', 'podman', 1),
             ('down',     'c-offline',  'kvm',    1),
             ('absent',   'c-offline',  'kvm',    1),
             ('known',    'd-unknown',  'podman', 1),
             ('unknown',  'd-unknown',  'kvm',    1)
         ) AS fixture(name, pool, sandbox, slots)",
    )
    .bind(Json(hardware))
    .execute(api.db().pool())
    .await
    .expect("register workers in the fixture pools");

    sqlx::query(
        "INSERT INTO build_jobs (repository_id, arch, package_name, repo_shard_id, job_name,
                                 srcmd5, versrel, bcnt, buildinfo, epoch, state, attempt,
                                 lease_id, lease_expires_at, worker_id, session_id, host_arch,
                                 resource_grant)
         SELECT r.id, 'x86_64', $2::text || ':' || fixture.name, p.repo_shard_id, fixture.name,
                '0123456789abcdef0123456789abcdef', '1-1', 1, '<buildinfo/>', 1, fixture.state, 1,
                nextval('build_job_lease_seq'), statement_timestamp() + interval '1 hour',
                'private-worker-' || fixture.name, 'session-' || fixture.name, 'x86_64',
                CASE WHEN fixture.priced THEN $3::jsonb END
         FROM repositories r JOIN projects p ON p.id = r.project_id
         CROSS JOIN (VALUES
             ('vm',       'building',   true),
             ('peer',     'dispatched', false),
             ('disabled', 'building',   true),
             ('unpriced', 'building',   false),
             ('down',     'building',   true),
             ('absent',   'dispatched', false)
         ) AS fixture(name, state, priced)
         WHERE r.id = $1",
    )
    .bind(repository)
    .bind(PACKAGE)
    .bind(Json(assigned_grant(8_000, 3 * GIB, 6 * GIB)))
    .execute(api.db().pool())
    .await
    .expect("publish a mix of priced and unpriced assignments");
}

fn charge(cpu_millis: u64, memory_bytes: u64, disk_bytes: u64) -> Value {
    json!({"cpu_millis": cpu_millis, "memory_bytes": memory_bytes, "disk_bytes": disk_bytes})
}

fn in_flight(charged: Value, priced_jobs: u64, unpriced_jobs: u64) -> Value {
    json!({"charged": charged, "priced_jobs": priced_jobs, "unpriced_jobs": unpriced_jobs})
}

#[tokio::test]
async fn live_capacity_and_charges_keep_offline_work_and_unknown_values_separate() {
    let api = SourceApi::configured(None, |api, _| {
        api.with_workers(Arc::new(Workers(worker_snapshot())))
    })
    .await;
    let admin = api.session(ADMIN).await;
    let repository = seed_target(&api).await;
    seed_in_flight(&api, repository).await;

    let response = get_json(&api, POOLS, &admin).await;
    let priced = charge(8_000, 3 * GIB, 6 * GIB);
    let empty = in_flight(charge(0, 0, 0), 0, 0);
    let host = charge(4_000, 4 * GIB, 8 * GIB);
    assert_eq!(
        response["pools"],
        json!([
            {
                "pool": "a-mixed",
                "online": {
                    "workers": 2, "workers_without_capacity": 0,
                    "capacity": charge(8_000, 12 * GIB, 24 * GIB),
                    "in_flight": in_flight(priced.clone(), 1, 1), "utilization": null
                },
                "offline": {"workers": 1, "in_flight": in_flight(priced.clone(), 1, 0)}
            },
            {
                "pool": "b-unpriced",
                "online": {
                    "workers": 1, "workers_without_capacity": 0, "capacity": host,
                    "in_flight": in_flight(Value::Null, 0, 1), "utilization": null
                },
                "offline": {"workers": 0, "in_flight": empty}
            },
            {
                "pool": "c-offline",
                "online": {
                    "workers": 0, "workers_without_capacity": 0, "capacity": null,
                    "in_flight": empty, "utilization": null
                },
                "offline": {"workers": 2, "in_flight": in_flight(priced, 1, 1)}
            },
            {
                "pool": "d-unknown",
                "online": {
                    "workers": 2, "workers_without_capacity": 1, "capacity": host,
                    "in_flight": empty, "utilization": null
                },
                "offline": {"workers": 0, "in_flight": empty}
            },
            {
                "pool": "z-idle",
                "online": {
                    "workers": 1, "workers_without_capacity": 0, "capacity": host,
                    "in_flight": empty, "utilization": {"cpu": 0.0, "memory": 0.0, "disk": 0.0}
                },
                "offline": {"workers": 0, "in_flight": empty}
            }
        ])
    );
    assert_private(&response);

    sqlx::query(
        "UPDATE build_jobs SET resource_grant = $1 WHERE worker_id = 'private-worker-peer'",
    )
    .bind(Json(assigned_grant(4_000, 3 * GIB, 6 * GIB)))
    .execute(api.db().pool())
    .await
    .expect("stage fully priced in-flight work");
    sqlx::query("UPDATE workers SET capacity = $1 WHERE worker_id = 'private-worker-vm'")
        .bind(Json(ResourceVector {
            cpu_millis: 12_000,
            memory_bytes: 12 * GIB,
            disk_bytes: 24 * GIB,
        }))
        .execute(api.db().pool())
        .await
        .expect("advertise explicit capacity for the KVM worker");
    let response = get_json(&api, POOLS, &admin).await;
    let online = &response["pools"][0]["online"];
    assert_eq!(online["capacity"], charge(16_000, 16 * GIB, 32 * GIB));
    assert_eq!(
        online["in_flight"],
        in_flight(charge(12_000, 6 * GIB, 12 * GIB), 2, 0)
    );
    assert_eq!(
        online["utilization"],
        json!({"cpu": 0.75, "memory": 0.375, "disk": 0.375})
    );
    api.close().await;
}

#[tokio::test]
async fn live_capacity_requires_worker_status() {
    let api = SourceApi::start().await;
    let admin = api.session(ADMIN).await;
    problem(
        &get(&api, POOLS, Some(&admin)).await,
        StatusCode::SERVICE_UNAVAILABLE,
    );
    api.close().await;
}
