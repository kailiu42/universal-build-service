use std::{
    io,
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    response::Response,
    serve::Listener,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use sha2::{Digest as _, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tower::ServiceExt as _;
use ubs_cachestore::{CacheStore, router};
use ubs_db::testing::TestDb;
use ubs_filestore::{Volume, VolumeIdentity, VolumeOptions};
use ubs_proto::{
    capability::{CapabilityKeyring, CapabilitySigner, CapabilityToken},
    dataplane::REPR_DIGEST,
    worker::v1::{CacheGrant, CapabilityClaims},
};
use ubs_storage_client::{
    ServiceToken,
    cache::{CACHE_CAPABILITY, CacheClass, CacheCreation, CacheKey, CacheMetadata},
    server::auth::{AuthError, CallerAuthenticator, ServiceTokenVerifier, Verification},
    v1::ErrorBody,
    worker::{CacheClient, CacheError, ConflictKind, DataPlaneError},
};

const PUBLIC_PEM: &str = "\
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAA6EHv/POEL4dcN0Y50vAmWfk1jCbpQ1fHdyGZBJVMbg=
-----END PUBLIC KEY-----
";
const KEY: &str = "cache-fixture";
const FETCH: &str = "fetch-supervisor";
const SERVICE: &str = "trusted-control-plane";
const ARTIFACT_READER: &str = "artifact-reader";
const LIMIT: Duration = Duration::from_secs(5);

struct Service(&'static str, AuthError);

impl ServiceTokenVerifier for Service {
    fn verify<'a>(&'a self, bearer: &'a str) -> Verification<'a> {
        Box::pin(async move {
            if bearer == self.0 {
                Ok(())
            } else {
                Err(self.1)
            }
        })
    }
}

fn token(grants: &[(i64, bool, bool)]) -> CapabilityToken {
    leased_token((1, 1), grants)
}

fn leased_token((job, lease): (i64, i64), grants: &[(i64, bool, bool)]) -> CapabilityToken {
    let mut der = [0; 48];
    der[..16].copy_from_slice(b"\x30\x2e\x02\x01\x00\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20");
    der[16..]
        .iter_mut()
        .zip(0..32)
        .for_each(|(dst, src)| *dst = src);
    let label = ["PRIVATE", "KEY"].join(" ");
    let pem = format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        STANDARD.encode(der)
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("wall time")
        .as_secs();
    CapabilitySigner::from_pkcs8_pem(KEY, &pem)
        .expect("test signer")
        .issue(&CapabilityClaims {
            job_id: job.try_into().expect("positive job"),
            attempt: 1,
            lease_id: lease.try_into().expect("positive lease"),
            worker_id: "build-worker".into(),
            issued_at: now - 1,
            not_after: now + 60,
            caches: grants
                .iter()
                .map(|&(domain, read, write)| CacheGrant {
                    domain,
                    read,
                    write,
                })
                .collect(),
            ..Default::default()
        })
        .expect("test capability")
}

async fn store(path: &Path, reserve_free_bytes: u64) -> CacheStore {
    CacheStore::new(
        Volume::open(
            path,
            VolumeIdentity::new("cache", "test"),
            VolumeOptions {
                reserve_free_bytes,
                ..VolumeOptions::default()
            },
        )
        .await
        .expect("open test volume"),
    )
}

fn app(store: CacheStore, pool: PgPool) -> Router {
    let keys = CapabilityKeyring::from_pem_entries([(KEY, PUBLIC_PEM)]).expect("test keys");
    router(
        store,
        pool,
        CallerAuthenticator::new(keys, Service(SERVICE, AuthError::Forbidden))
            .with_fetch_service(Service(FETCH, AuthError::Forbidden)),
        1024 * 1024,
    )
}

fn lazy_pool() -> PgPool {
    PgPoolOptions::new()
        .connect_lazy("postgres://127.0.0.1/cachestore_routes_do_not_access_db")
        .expect("unused cache route pool")
}

struct PublicationFixture {
    db: TestDb,
    repository: i64,
    shard: i64,
}

impl PublicationFixture {
    async fn start() -> Self {
        let db = TestDb::start().await;
        let (repository, shard) = sqlx::query_as(
            "WITH shards AS (
                 INSERT INTO storage_shards (kind, name, internal_url, external_url)
                 VALUES ('src', 'src', 'https://src.internal', 'https://src.example'),
                        ('repo', 'repo', 'https://repo.internal', 'https://repo.example')
                 RETURNING id, kind
             ), project AS (
                 INSERT INTO projects (name, src_shard_id, repo_shard_id)
                 SELECT 'Composition', src.id, repo.id FROM shards src CROSS JOIN shards repo
                 WHERE src.kind = 'src' AND repo.kind = 'repo' RETURNING id, repo_shard_id
             ), domain AS (
                 INSERT INTO yocto_domains (id, name) OVERRIDING SYSTEM VALUE
                 VALUES (2, 'local'), (3, 'other') RETURNING id
             ), composition AS (
                 INSERT INTO yocto_projects (project_id, role, domain_id)
                 SELECT project.id, 'composition', domain.id FROM project CROSS JOIN domain
                 WHERE domain.id = 2
             ), repo AS (
                 INSERT INTO repositories (project_id, name)
                 SELECT id, 'standard' FROM project RETURNING id
             )
             SELECT repo.id, project.repo_shard_id FROM repo CROSS JOIN project",
        )
        .fetch_one(db.db().pool())
        .await
        .expect("create composition");
        Self {
            db,
            repository,
            shard,
        }
    }

    fn pool(&self) -> &PgPool {
        self.db.db().pool()
    }

    async fn lease(&self, phase: &str) -> (i64, i64) {
        self.lease_with_baseline(phase, None).await
    }

    async fn lease_with_baseline(
        &self,
        phase: &str,
        baseline: Option<(&str, Option<&str>)>,
    ) -> (i64, i64) {
        let (blob, sigdata) = baseline.unzip();
        sqlx::query_as(
            "WITH target AS (
                 INSERT INTO yocto_targets (repository_id, arch) VALUES ($1, 'x86_64')
                 ON CONFLICT DO NOTHING
             ), context AS (
                 INSERT INTO yocto_contexts (repository_id, arch, digest, inputs)
                 SELECT $1, 'x86_64', encode(sha256(convert_to($3, 'UTF8')), 'hex'),
                        jsonb_build_object('domain_id', 2, 'layers', '[]'::jsonb,
                                           'bitbake', jsonb_build_object('project', 'Composition'))
                 WHERE $3 <> 'build' RETURNING id, inputs
             ), job AS (
                 INSERT INTO build_jobs (repository_id, arch, package_name, repo_shard_id,
                     job_name, srcmd5, versrel, bcnt, epoch, kind, task_spec, state,
                     attempt, lease_id, lease_expires_at, session_id, worker_id)
                 SELECT $1, 'x86_64', $3, $2, $3, 'fixture', '', 0, 1,
                        'yocto_prepare', inputs, 'building', 1, nextval('build_job_lease_seq'),
                        clock_timestamp() + interval '5 minutes', 'session', 'build-worker'
                 FROM context
                 UNION ALL
                 SELECT $1, 'x86_64', $3, $2, $3, 'fixture', '', 0, 1,
                        'yocto_build', '{\"execution\":{\"domain_chain\":[2],\"feed_enabled\":false}}',
                        'building', 1, nextval('build_job_lease_seq'),
                        clock_timestamp() + interval '5 minutes', 'session', 'build-worker'
                 WHERE $3 = 'build'
                 RETURNING id, lease_id
             ), preparation AS (
                 INSERT INTO yocto_preparations
                     (kind, context_id, repository_id, arch, job_id, generation, settled_at,
                      baseline_plan_id, baseline_context_id, baseline_blob_sha256,
                      baseline_sigdata_sha256)
                 SELECT $3, context.id, $1, 'x86_64', job.id,
                        CASE WHEN $3 = 'plan' THEN 1 END,
                        CASE WHEN $3 = 'plan' THEN 0 END,
                        CASE WHEN $4::text IS NOT NULL THEN 1 END,
                        CASE WHEN $4::text IS NOT NULL THEN context.id END, $4, $5
                 FROM context CROSS JOIN job
             )
             SELECT id, lease_id FROM job",
        )
        .bind(self.repository)
        .bind(self.shard)
        .bind(phase)
        .bind(blob)
        .bind(sigdata.flatten())
        .fetch_one(self.pool())
        .await
        .expect("create leased job")
    }

    async fn expire(&self, job: i64) {
        sqlx::query("UPDATE build_jobs SET lease_expires_at = clock_timestamp() WHERE id = $1")
            .bind(job)
            .execute(self.pool())
            .await
            .expect("expire job");
    }
}

async fn seed(store: &CacheStore, class: CacheClass, path: &str, body: &[u8]) {
    let key = CacheKey::new(2, class, path).expect("seed key");
    let mut writer = store.stage().await.expect("stage");
    writer.write_chunk(body).await.expect("write staged object");
    store
        .publish(writer, &key, None)
        .await
        .expect("seed object");
}

#[tokio::test]
async fn artifact_reader_is_limited_to_internal_plan_and_attribution_reads() {
    let temp = tempfile::tempdir().expect("volume");
    let store = store(temp.path(), 0).await;
    let keys = CapabilityKeyring::from_pem_entries([(KEY, PUBLIC_PEM)]).expect("test keys");
    let app = router(
        store.clone(),
        lazy_pool(),
        CallerAuthenticator::new(keys, Service(SERVICE, AuthError::Forbidden))
            // A Kubernetes TokenReview audience mismatch can be returned as status.error.
            .with_fetch_service(Service(FETCH, AuthError::Unavailable))
            .with_artifact_reader(Service(ARTIFACT_READER, AuthError::InvalidToken)),
        1024 * 1024,
    );
    let plan = b"plan body";
    let diff = b"diff archive";
    let plan_sha = hex::encode(Sha256::digest(plan));
    let diff_sha = hex::encode(Sha256::digest(diff));
    let plan_path = format!("/v1/cache-internal/2/plan/{plan_sha}.json.zst");
    let diff_path = format!("/v1/cache-internal/2/attribution/{plan_sha}/diff-{diff_sha}.tar.zst");
    let sstate_path = "/v1/cache/2/sstate/item";
    let fetch_path = "/v1/cache-fetch/2/download/item";
    seed(
        &store,
        CacheClass::Plan,
        &format!("{plan_sha}.json.zst"),
        plan,
    )
    .await;
    seed(
        &store,
        CacheClass::Attribution,
        &format!("{plan_sha}/diff-{diff_sha}.tar.zst"),
        diff,
    )
    .await;
    seed(&store, CacheClass::Sstate, "item", b"sstate").await;
    seed(&store, CacheClass::Download, "item", b"tar").await;
    for (path, body) in [(&plan_path, &plan[..]), (&diff_path, &diff[..])] {
        for credential in [ARTIFACT_READER, SERVICE] {
            let response = request(&app, Method::GET, path, credential, b"", b"").await;
            assert_eq!(response.status(), StatusCode::OK, "{credential} GET {path}");
            assert_eq!(
                to_bytes(response.into_body(), 1024)
                    .await
                    .expect("artifact body"),
                body
            );
            let response = request(&app, Method::HEAD, path, credential, b"", b"").await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "{credential} HEAD {path}"
            );
            assert_eq!(response.headers()[REPR_DIGEST], digest(body));
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                body.len().to_string()
            );
            assert!(
                to_bytes(response.into_body(), 0)
                    .await
                    .expect("HEAD body")
                    .is_empty()
            );
        }
    }

    let download_path = "/v1/cache-internal/2/download/item";
    assert_eq!(
        request(&app, Method::HEAD, download_path, SERVICE, b"", b"")
            .await
            .status(),
        StatusCode::OK
    );
    for (method, path) in [
        (Method::HEAD, download_path),
        (Method::GET, download_path),
        (Method::HEAD, "/v1/cache-internal/2/sstate/item"),
        (Method::GET, "/v1/cache-internal/2/sstate/item"),
        (Method::GET, sstate_path),
        (Method::PUT, sstate_path),
        (Method::PUT, plan_path.as_str()),
        (Method::PUT, fetch_path),
    ] {
        assert_eq!(
            request(&app, method.clone(), path, ARTIFACT_READER, b"", b"")
                .await
                .status(),
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(bytes)))
}

async fn request(
    app: &Router,
    method: Method,
    route: &str,
    bearer: &str,
    payload: &'static [u8],
    expected: &'static [u8],
) -> Response {
    request_as(app, method, route, (bearer, None), payload, expected).await
}

async fn request_as(
    app: &Router,
    method: Method,
    route: &str,
    (bearer, capability): (&str, Option<&CapabilityToken>),
    payload: &'static [u8],
    expected: &'static [u8],
) -> Response {
    let mut request = Request::builder()
        .method(method.clone())
        .uri(route)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    if let Some(capability) = capability {
        request = request.header(CACHE_CAPABILITY, format!("Bearer {}", capability.as_str()));
    }
    if method == Method::PUT {
        request = request
            .header(header::CONTENT_LENGTH, payload.len())
            .header(header::IF_NONE_MATCH, "*")
            .header("content-digest", digest(expected));
    }
    app.clone()
        .oneshot(request.body(Body::from(payload)).expect("request"))
        .await
        .expect("test response")
}

#[tokio::test]
async fn immutable_worker_writes_and_isolated_reads() {
    let temp = tempfile::tempdir().expect("volume");
    let fixture = PublicationFixture::start().await;
    let lease = fixture.lease("build").await;
    let app = app(store(temp.path(), 0).await, fixture.pool().clone());
    let acl = leased_token(
        lease,
        &[(1, true, false), (2, true, true), (3, true, false)],
    );
    let key = "/v1/cache/2/sstate/dir/item";
    let bytes: &[u8] = b"one immutable entry";
    for (body, expected, status) in [
        (
            &b"wrong"[..],
            &b"right"[..],
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (bytes, bytes, StatusCode::CREATED),
        (bytes, bytes, StatusCode::NO_CONTENT),
        (&b"other"[..], &b"other"[..], StatusCode::CONFLICT),
    ] {
        assert_eq!(
            request(&app, Method::PUT, key, acl.as_str(), body, expected)
                .await
                .status(),
            status
        );
    }
    for class in ["sstate", "download", "plan", "attribution"] {
        let domain = if class == "sstate" { 1 } else { 2 };
        let path = format!("/v1/cache/{domain}/{class}/dir/item");
        assert_eq!(
            request(&app, Method::PUT, &path, acl.as_str(), bytes, bytes)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    for domain in [1, 3, 4] {
        let path = format!("/v1/cache/{domain}/sstate/dir/item");
        let status = if domain == 4 {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(
            request(&app, Method::GET, &path, acl.as_str(), b"", b"")
                .await
                .status(),
            status
        );
    }
    for method in [Method::GET, Method::HEAD] {
        let response = request(&app, method.clone(), key, acl.as_str(), b"", b"").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            bytes.len().to_string()
        );
        assert_eq!(response.headers()[REPR_DIGEST], digest(bytes));
        let body = to_bytes(response.into_body(), 1024)
            .await
            .expect("read cached bytes");
        assert_eq!(
            body.as_ref(),
            if method == Method::GET { bytes } else { b"" }
        );
    }
    let ancestor = token(&[(2, true, false)]);
    assert_eq!(
        request(&app, Method::GET, key, ancestor.as_str(), b"", b"")
            .await
            .status(),
        StatusCode::OK,
    );
    let no_ancestor = token(&[(3, true, true)]);
    assert_eq!(
        request(&app, Method::GET, key, no_ancestor.as_str(), b"", b"")
            .await
            .status(),
        StatusCode::FORBIDDEN,
    );
    fixture.expire(lease.0).await;
    for path in [key, "/v1/cache/2/sstate/new"] {
        let response = request(&app, Method::PUT, path, acl.as_str(), bytes, bytes).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let error: ErrorBody = serde_json::from_slice(
            &to_bytes(response.into_body(), 1024)
                .await
                .expect("error body"),
        )
        .expect("structured error");
        assert_eq!(error.error, "fenced");
    }
    assert_eq!(
        request(
            &app,
            Method::GET,
            "/v1/cache/2/sstate/new",
            acl.as_str(),
            b"",
            b""
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );
    fixture.db.close().await;
}

#[tokio::test]
async fn preparation_artifact_reads_require_the_exact_pinned_object_and_live_lease() {
    let temp = tempfile::tempdir().expect("volume");
    let store = store(temp.path(), 0).await;
    let fixture = PublicationFixture::start().await;
    let plan_bytes = b"pinned plan";
    let previous_sigdata = b"pinned sigdata";
    let blob = hex::encode(Sha256::digest(plan_bytes));
    let sigdata = hex::encode(Sha256::digest(previous_sigdata));
    let fetch_lease = fixture
        .lease_with_baseline("fetch", Some((&blob, Some(&sigdata))))
        .await;
    let plan_lease = fixture
        .lease_with_baseline("plan", Some((&blob, Some(&sigdata))))
        .await;
    let fetch = leased_token(fetch_lease, &[(2, true, false), (3, true, false)]);
    let plan = leased_token(plan_lease, &[(2, true, false), (3, true, false)]);
    let plan_key = format!("{blob}.json.zst");
    let sigdata_key = format!("{blob}/sigdata-{sigdata}.tar.zst");
    seed(&store, CacheClass::Plan, &plan_key, plan_bytes).await;
    seed(
        &store,
        CacheClass::Attribution,
        &sigdata_key,
        previous_sigdata,
    )
    .await;
    let app = app(store, fixture.pool().clone());
    let plan_path = format!("/v1/cache/2/plan/{plan_key}");
    let sigdata_path = format!("/v1/cache/2/attribution/{sigdata_key}");
    for (token, path, body) in [
        (&fetch, &plan_path, plan_bytes.as_slice()),
        (&plan, &plan_path, plan_bytes.as_slice()),
        (&plan, &sigdata_path, previous_sigdata.as_slice()),
    ] {
        let response = request(&app, Method::GET, path, token.as_str(), b"", b"").await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            to_bytes(response.into_body(), 1024).await.expect("body"),
            body,
            "{path}"
        );
    }
    for (token, path) in [
        (&fetch, format!("/v1/cache/2/plan/{sigdata}.json.zst")),
        (&fetch, sigdata_path.clone()),
        (&plan, format!("/v1/cache/2/plan/{sigdata}.json.zst")),
        (&plan, format!("/v1/cache/3/attribution/{sigdata_key}")),
        (
            &plan,
            format!("/v1/cache/2/attribution/{sigdata}/sigdata-{sigdata}.tar.zst"),
        ),
        (
            &plan,
            format!("/v1/cache/2/attribution/{blob}/sigdata-{blob}.tar.zst"),
        ),
        (
            &plan,
            format!("/v1/cache/2/attribution/{blob}/diff-{sigdata}.tar.zst"),
        ),
    ] {
        let response = request(&app, Method::GET, &path, token.as_str(), b"", b"").await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    fixture.expire(plan_lease.0).await;
    let response = request(&app, Method::GET, &sigdata_path, plan.as_str(), b"", b"").await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    fixture.db.close().await;
}

#[tokio::test]
async fn fetch_and_control_plane_use_separate_credentials() {
    let temp = tempfile::tempdir().expect("volume");
    let store = store(temp.path(), 0).await;
    let fixture = PublicationFixture::start().await;
    let fetch_lease = fixture.lease("fetch").await;
    let fetch = leased_token(fetch_lease, &[(2, true, true), (3, true, true)]);
    let plan_lease = fixture.lease("plan").await;
    let plan = leased_token(plan_lease, &[(2, true, true)]);
    let app = app(store.clone(), fixture.pool().clone());
    let plan_sha = hex::encode(Sha256::digest(b"tar"));
    let plan_path = format!("/v1/cache-internal/2/plan/{plan_sha}.json.zst");
    let attribution =
        format!("/v1/cache-internal/2/attribution/{plan_sha}/sigdata-{plan_sha}.tar.zst");
    for (caller, path, status) in [
        (
            FETCH,
            "/v1/cache-fetch/2/download/a.tar",
            StatusCode::CREATED,
        ),
        (
            FETCH,
            "/v1/cache-fetch/2/download/a.tar.done",
            StatusCode::BAD_REQUEST,
        ),
        (FETCH, "/v1/cache-fetch/2/plan/path", StatusCode::FORBIDDEN),
        (
            FETCH,
            "/v1/cache-fetch/3/download/wrong-domain",
            StatusCode::CONFLICT,
        ),
        (
            SERVICE,
            "/v1/cache-fetch/2/download/b.tar",
            StatusCode::FORBIDDEN,
        ),
        (
            fetch.as_str(),
            "/v1/cache-fetch/2/download/c.tar",
            StatusCode::FORBIDDEN,
        ),
    ] {
        assert_eq!(
            request_as(
                &app,
                Method::PUT,
                path,
                (caller, Some(&fetch)),
                b"tar",
                b"tar"
            )
            .await
            .status(),
            status
        );
    }
    for path in [&plan_path, &attribution] {
        for (caller, signed, status) in [
            (SERVICE, None, StatusCode::UNAUTHORIZED),
            (FETCH, Some(&plan), StatusCode::FORBIDDEN),
            (SERVICE, Some(&fetch), StatusCode::CONFLICT),
            (SERVICE, Some(&plan), StatusCode::CREATED),
        ] {
            assert_eq!(
                request_as(&app, Method::PUT, path, (caller, signed), b"tar", b"tar")
                    .await
                    .status(),
                status,
                "{path}"
            );
        }
    }
    fixture.expire(fetch_lease.0).await;
    assert_eq!(
        request_as(
            &app,
            Method::PUT,
            "/v1/cache-fetch/2/download/a.tar",
            (FETCH, Some(&fetch)),
            b"tar",
            b"tar",
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    for (caller, path, status) in [
        (SERVICE, plan_path.as_str(), StatusCode::OK),
        (
            SERVICE,
            "/v1/cache-internal/2/download/a.tar",
            StatusCode::FORBIDDEN,
        ),
        (FETCH, plan_path.as_str(), StatusCode::FORBIDDEN),
        (fetch.as_str(), "/v1/cache/2/download/a.tar", StatusCode::OK),
    ] {
        assert_eq!(
            request(&app, Method::GET, path, caller, b"", b"")
                .await
                .status(),
            status
        );
    }
    let path = "/v1/cache-internal/2/download/a.tar";
    let key = CacheKey::new(2, CacheClass::Download, "a.tar").expect("download key");
    let before = UNIX_EPOCH + Duration::from_secs(1);
    store
        .get_untouched(&key)
        .await
        .expect("download")
        .file
        .into_std()
        .await
        .set_modified(before)
        .expect("age download before probing");
    let response = request(&app, Method::HEAD, path, SERVICE, b"", b"").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "3");
    assert_eq!(response.headers()[REPR_DIGEST], digest(b"tar"));
    assert!(
        to_bytes(response.into_body(), 0)
            .await
            .expect("HEAD body")
            .is_empty()
    );
    let after = store
        .get_untouched(&key)
        .await
        .expect("download")
        .file
        .metadata()
        .await
        .expect("download stat")
        .modified()
        .expect("mtime");
    assert_eq!(after, before);
    assert_eq!(
        request(&app, Method::HEAD, path, FETCH, b"", b"")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    fixture.db.close().await;
}

#[tokio::test]
async fn space_reserve_rejects_writes_but_allows_reads_after_reopen() {
    let temp = tempfile::tempdir().expect("volume");
    let acl = token(&[(2, true, true)]);
    let key = "/v1/cache/2/sstate/a";
    seed(
        &store(temp.path(), 0).await,
        CacheClass::Sstate,
        "a",
        b"saved",
    )
    .await;
    let full = app(store(temp.path(), u64::MAX).await, lazy_pool());
    assert_eq!(
        request(
            &full,
            Method::PUT,
            "/v1/cache/2/sstate/b",
            acl.as_str(),
            b"x",
            b"x"
        )
        .await
        .status(),
        StatusCode::INSUFFICIENT_STORAGE
    );
    let persisted = request(&full, Method::GET, key, acl.as_str(), b"", b"").await;
    assert_eq!(persisted.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(persisted.into_body(), 16).await.expect("body"),
        "saved"
    );
}

struct Tls {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
}

impl Listener for Tls {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (tcp, addr) = Listener::accept(&mut self.tcp).await;
            if let Ok(Ok(tls)) = timeout(LIMIT, self.acceptor.accept(tcp)).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.local_addr()
    }
}

async fn tls() -> (Tls, String) {
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().expect("generate local CA");
    let ca_cert = ca.self_signed(&ca_key).expect("self-sign local CA");
    let key = KeyPair::generate().expect("generate loopback key");
    let cert = CertificateParams::new(vec!["127.0.0.1".into()])
        .expect("loopback SAN")
        .signed_by(&key, &Issuer::new(ca, ca_key))
        .expect("issue server certificate");
    #[expect(
        deprecated,
        reason = "loopback fixture uses the project's ring provider"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let mut config = rustls::ServerConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .expect("TLS versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .expect("TLS cert and key");
    config.alpn_protocols.push(b"http/1.1".to_vec());
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    (
        Tls {
            tcp,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        },
        ca_cert.pem(),
    )
}

#[tokio::test]
async fn worker_client_transfers_objects_over_tls() {
    let temp = tempfile::tempdir().expect("volume");
    let fixture = PublicationFixture::start().await;
    let build_lease = fixture.lease("build").await;
    let plan_lease = fixture.lease("plan").await;
    let app = app(store(temp.path(), 0).await, fixture.pool().clone());
    let (listener, ca) = tls().await;
    let origin = format!("https://{}", listener.local_addr().expect("address"));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let client = CacheClient::builder(&origin)
        .expect("client")
        .ca_pem(ca.as_bytes())
        .connect_timeout(LIMIT)
        .read_timeout(LIMIT)
        .create_timeout(LIMIT)
        .build()
        .expect("TLS client");
    let path = temp.path().join("upload");
    let bytes = b"client transfer";
    std::fs::write(&path, bytes).expect("fixture");
    let key = CacheKey::new(2, CacheClass::Sstate, "dir/item").expect("valid key");
    let meta = CacheMetadata {
        sha256: hex::encode(Sha256::digest(bytes))
            .try_into()
            .expect("hex digest"),
        size: bytes.len() as u64,
    };
    let acl = leased_token(build_lease, &[(2, true, true)]);
    assert_eq!(
        client
            .create(&key, &meta, &acl, &path)
            .await
            .expect("create"),
        CacheCreation::Created
    );
    let mut output = Vec::new();
    assert_eq!(
        client
            .read(&key, &meta.sha256, &acl, &mut output)
            .await
            .expect("read"),
        meta
    );
    assert_eq!(output, bytes);
    let credential_path = temp.path().join("service-token");
    std::fs::write(&credential_path, SERVICE).expect("fixture service credential");
    let credential = ServiceToken::new(credential_path);
    let plan_key =
        CacheKey::new(2, CacheClass::Plan, &format!("{}.json.zst", meta.sha256)).expect("plan key");
    let plan_cap = leased_token(plan_lease, &[(2, true, true)]);
    assert_eq!(
        client
            .create_artifact(&plan_key, &meta, &credential, &plan_cap, &path)
            .await
            .expect("publish plan"),
        CacheCreation::Created
    );
    output.clear();
    client
        .read_internal(&plan_key, &meta.sha256, &credential, 1024, &mut output)
        .await
        .expect("read internal plan");
    assert_eq!(output, bytes);
    fixture.expire(plan_lease.0).await;
    assert!(matches!(
        client
            .create_artifact(&plan_key, &meta, &credential, &plan_cap, &path)
            .await,
        Err(CacheError::Transfer(DataPlaneError::Conflict(
            ConflictKind::Fenced
        )))
    ));
    task.abort();
    fixture.db.close().await;
}
