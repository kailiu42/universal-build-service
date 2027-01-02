//! Exercises the production scheduler RPC and Kubernetes authentication on a standby.

use std::future::pending;
use std::num::NonZeroU32;
use std::path::Path;

use anyhow::{Context as _, Result, ensure};
use axum::body::{Body, to_bytes};
use axum::http::{Request as HttpRequest, header};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::{fs, time};
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::Endpoint;
use tonic::{Code, Request};
use tower::ServiceExt as _;
use ubs_config::components::BuildInfoAuthConfig;
use ubs_db::build::transfers::{PreparedFile, PreparedTree};
use ubs_db::pool::Db;
use ubs_db::source::meta::{ProjectMetaChildren, RepositorySpec};
use ubs_db::source::packages::{PackageRepository as _, PgPackages};
use ubs_db::source::prjconf::{NewProjectConfig, PgProjectConfigs, ProjectConfigRepository as _};
use ubs_db::source::projects::{PgProjects, ProjectMetaSpec, ProjectRepository as _};
use ubs_db::source::revisions::{NewRevision, PgSources, SourceRepository as _, TreeEntry};
use ubs_db::storage::{ShardDefault, ShardKind};
use ubs_db::testing::TestDb;
use ubs_model::types::{Rev, SrcMd5};
use ubs_model::xml::{self, BuildInfo};
use ubs_scheduler::Scheduler;
use ubs_source::{buildconfig, srcstore};
use ubs_storage_client::buildinfo::{
    MAX_REQUEST_BYTES,
    proto::{
        GetBuildInfoRequest, build_info_service_client::BuildInfoServiceClient,
        get_build_info_request::Subject,
    },
};
use ubs_storage_client::{BlobInfo, StorageClient};

#[path = "../src/buildinfo_config.rs"]
mod buildinfo_config;
#[path = "support/server.rs"]
mod fixture_server;
#[path = "support/storage.rs"]
mod storage_fixture;
#[path = "support/token_review.rs"]
mod token_review;

use fixture_server::{DEADLINE, Server};
use storage_fixture::{
    authenticator, bind_shard, open_repo, open_source, peer_storage, serve_http,
};
use token_review::{ADMIN_ACCOUNT, TokenReview};

const AUDIENCE: &str = "ubs-buildinfo";
const PROJECT: &str = "Test:BuildInfo";
const REPO: &str = "standard";
const ARCH: &str = "x86_64";
const ARM_ARCH: &str = "aarch64";
const PACKAGE: &str = "test";
const RECIPE: &str = "test.spec";
const EPOCH: u64 = 1_767_225_600;
const ARM_EPOCH: u64 = EPOCH + 1;
const STORAGE_TOKEN: &str = "fixture-storage-token";
const SPEC: &[u8] = b"Name: test\nVersion: 1\nRelease: 1\nSummary: Test\nLicense: MIT\n";

#[tokio::test]
async fn standby_rpc_authenticates_callers_and_limits_messages() -> Result<()> {
    let db = TestDb::start().await;
    let dir = tempfile::tempdir()?;
    let (storage, source_server, repo_server, srcmd5) = seed(db.db(), dir.path()).await?;
    let review = TokenReview::start(dir.path(), AUDIENCE).await?;
    let scheduler = Scheduler::new(
        db.db().clone(),
        storage,
        ARCH.parse()?,
        dir.path().join("solv"),
        "scheduler-standby".into(),
    );

    // A configured listener must fail startup without a readable reviewer token.
    let missing = dir.path().join("missing-reviewer-token");
    let max_concurrency = NonZeroU32::MIN;
    let startup = time::timeout(
        DEADLINE,
        scheduler
            .buildinfo_server(max_concurrency, buildinfo_config::render)
            .prepare(
                TcpListener::bind(("127.0.0.1", 0)).await?,
                auth(&review, &missing)?,
                pending(),
            ),
    )
    .await?;
    assert!(startup.is_err(), "started without a reviewer credential");

    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let service = scheduler.buildinfo_server(max_concurrency, buildinfo_config::render);
    let config = auth(&review, &review.review_token)?;
    let server = Server::spawn(|shutdown| async move {
        service
            .prepare(listener, config, shutdown.cancelled_owned())
            .await?
            .await
    });
    let mut client = BuildInfoServiceClient::new(
        Endpoint::from_shared(endpoint)?
            .timeout(DEADLINE)
            .connect_lazy(),
    );
    let allowed = bearer(&review.admin_token).await?;
    let denied = bearer(&review.signing_token).await?;
    let error = client
        .get_build_info(named(&denied, Some(SPEC.to_vec())))
        .await
        .expect_err("an authenticated account outside the allowlist must not see buildinfo");
    assert_eq!(error.code(), Code::PermissionDenied, "{error}");

    let mut tx = db
        .db()
        .pool()
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    // This is the renderer used by the public `_buildconfig` endpoint.
    let config = buildconfig::build_config(&mut tx, &PROJECT.parse()?, &REPO.parse()?, None)
        .await?
        .context("canonical build configuration")?;
    tx.commit().await?;
    // The plain POST contains only the recipe and supplies no filename;
    // the manifest and recipe name must still refer to the stored source.
    for (method, upload) in [("GET", None), ("POST", Some(SPEC.to_vec()))] {
        let response = client
            .get_build_info(named(&allowed, upload))
            .await?
            .into_inner();
        let info: BuildInfo = xml::from_str(&response.buildinfo_xml)?;
        assert_eq!(info.error, None, "{method}");
        assert_eq!(
            info.project.as_ref().map(|name| name.as_str()),
            Some(PROJECT)
        );
        assert_eq!(
            info.repository.as_ref().map(|name| name.as_str()),
            Some(REPO)
        );
        assert_eq!(info.arch.as_ref().map(|name| name.as_str()), Some(ARCH));
        assert_eq!(
            info.package.as_ref().map(|name| name.as_str()),
            Some(PACKAGE)
        );
        assert_eq!(info.buildtime, Some(EPOCH), "{method}");
        let rendered = info.config.as_deref().context("public buildinfo config")?;
        assert_eq!(rendered, config.as_str(), "{method}");
        assert!(
            rendered
                .lines()
                .any(|line| line == "%define _obs_feature_exclude_cpu_constraints 1"),
            "{method}: x86 buildinfo config must retain the ARM-only feature macro"
        );
        assert_eq!(info.srcmd5.as_ref(), Some(&srcmd5), "{method}");
        assert_eq!(info.verifymd5.as_ref(), Some(&srcmd5), "{method}");
        assert_eq!(info.file.as_deref(), Some(RECIPE), "{method}");
    }

    // Protobuf adds fields around the upload, so this exceeds the wire limit.
    let error = client
        .get_build_info(named(&allowed, Some(vec![0; MAX_REQUEST_BYTES])))
        .await
        .expect_err("the server must reject an oversized protobuf message before decoding it");
    assert_eq!(error.code(), Code::OutOfRange, "{error}");

    drop(client);
    server.stop().await?;
    review.server.stop().await?;
    source_server.stop().await?;
    repo_server.stop().await?;
    db.close().await;
    Ok(())
}

async fn seed(db: &Db, dir: &Path) -> Result<(StorageClient, Server, Server, SrcMd5)> {
    let mut tx = db.pool().begin().await?;
    let (src_listener, src_endpoint) =
        bind_shard(&mut tx, ShardKind::Src, "main", ShardDefault::Promote).await?;
    let (repo_listener, repo_endpoint) =
        bind_shard(&mut tx, ShardKind::Repo, "main", ShardDefault::Promote).await?;
    let project = PgProjects.create(&mut tx, &PROJECT.parse()?).await?;
    PgProjects
        .replace_meta(
            &mut tx,
            project.id,
            &ProjectMetaSpec {
                children: ProjectMetaChildren {
                    repositories: vec![RepositorySpec {
                        name: REPO.parse()?,
                        rebuild: None,
                        block: None,
                        linked_build: None,
                        paths: vec![],
                        architectures: vec![ARCH.parse()?, ARM_ARCH.parse()?],
                    }],
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await?;
    let package = PgPackages
        .create(&mut tx, project.id, &PACKAGE.parse()?)
        .await?;
    let actor = "buildinfo-fixture".parse()?;
    let config = format!(
        "\
Type: spec
# Explicit epoch <fixture> & config
%ifarch {ARCH}
BuildFlags: buildtime:{EPOCH}
%endif
%ifarch {ARM_ARCH}
%if 0%{{?_obs_feature_exclude_cpu_constraints}}
BuildFlags: buildtime:{ARM_EPOCH}
%endif
%endif
"
    );
    PgProjectConfigs
        .commit(
            &mut tx,
            project.id,
            NewProjectConfig {
                content: &config,
                user_login: &actor,
                comment: None,
                request_id: None,
            },
        )
        .await?;
    tx.commit().await?;

    let storage = peer_storage(db, &dir.join("storage.token"), STORAGE_TOKEN)?;
    let auth = authenticator(STORAGE_TOKEN)?;
    let source = open_source(
        &dir.join("source"),
        &src_endpoint,
        db,
        auth.clone(),
        storage.clone(),
    )
    .await?;
    let source = srcstore::router(source);
    let sources = [
        (RECIPE, SPEC),
        ("README", b"Full source manifest\n" as &[u8]),
    ];
    let mut files = Vec::with_capacity(sources.len());
    for (name, data) in sources {
        let response = source
            .clone()
            .oneshot(
                HttpRequest::put(format!("/v1/src/{PROJECT}/{PACKAGE}/{name}"))
                    .header(header::AUTHORIZATION, format!("Bearer {STORAGE_TOKEN}"))
                    .body(Body::from(data))?,
            )
            .await?;
        ensure!(
            response.status().is_success(),
            "upload {name}: {}",
            response.status()
        );
        let blob: BlobInfo = serde_json::from_slice(&to_bytes(response.into_body(), 1024).await?)?;
        files.push(PreparedFile {
            name: name.parse()?,
            md5: blob.md5,
            sha256: blob.sha256,
            size: blob.size,
        });
    }
    let srcmd5 = PreparedTree::content_digest(&files)?;
    let tree: Vec<_> = files.iter().map(TreeEntry::from).collect();
    let mut tx = db.pool().begin().await?;
    PgSources
        .put_tree(&mut tx, package.id, &srcmd5, &tree)
        .await?;
    PgSources
        .insert_revision(
            &mut tx,
            package.id,
            NewRevision {
                rev: Rev::new(1),
                vrev: None,
                srcmd5: &srcmd5,
                version: Some("1"),
                user_login: &actor,
                comment: None,
                request_id: None,
            },
            None,
        )
        .await?;
    tx.commit().await?;

    // Repostore materializes the empty solver snapshot on demand; no job or
    // scheduler leader is needed for either request.
    let repo = open_repo(
        &dir.join("repo"),
        &repo_endpoint,
        db,
        auth,
        Default::default(),
    )
    .await?;
    Ok((
        storage,
        serve_http(src_listener, source),
        serve_http(repo_listener, repo.router()),
        srcmd5,
    ))
}

fn auth(review: &TokenReview, token_file: &Path) -> Result<BuildInfoAuthConfig> {
    Ok(serde_json::from_value(json!({
        "audience": AUDIENCE,
        "allowed_service_accounts": [ADMIN_ACCOUNT],
        "token_review": {
            "api_server": review.endpoint,
            "ca_file": review.ca_file,
            "token_file": token_file
        }
    }))?)
}

async fn bearer(token_file: &Path) -> Result<MetadataValue<Ascii>> {
    let token = fs::read_to_string(token_file).await?;
    Ok(format!("Bearer {}", token.trim()).parse()?)
}

fn named(
    authorization: &MetadataValue<Ascii>,
    upload: Option<Vec<u8>>,
) -> Request<GetBuildInfoRequest> {
    let mut request = Request::new(GetBuildInfoRequest {
        project: PROJECT.into(),
        repository: REPO.into(),
        arch: ARCH.into(),
        subject: Some(Subject::Package(PACKAGE.into())),
        upload,
        ..Default::default()
    });
    request
        .metadata_mut()
        .insert("authorization", authorization.clone());
    request
}
