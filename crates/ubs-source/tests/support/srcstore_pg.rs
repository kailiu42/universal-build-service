use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Method, Request, StatusCode};
use serde::de::DeserializeOwned;
use tower::ServiceExt as _;
use ubs_db::pool::Db;
use ubs_db::source::packages::{Package, PackageRepository, PgPackages};
use ubs_db::source::prjconf::{NewProjectConfig, PgProjectConfigs, ProjectConfigRepository};
use ubs_db::source::projects::{PgProjects, Project, ProjectRepository};
use ubs_db::source::revisions::{PgSources, SourceRepository, SourceRevision};
use ubs_db::storage::{NewStorageShard, ShardDefault, ShardKind};
use ubs_db::testing::TestDb;
use ubs_filestore::{Volume, VolumeIdentity, VolumeOptions};
use ubs_model::types::{FileName, PackageName, Rev, SrcMd5};
use ubs_proto::capability::CapabilityKeyring;
use ubs_storage_client::v1::{
    CommitEntry, CommitFiles, CommitTarget, PackageCommitRequest, PackageCommitResponse,
    encode_binary_name,
};
use ubs_storage_client::{BlobInfo, ShardCatalog, ShardId};

use super::support;
use super::ubs_source::placement::PgShardCatalog;
use super::ubs_source::srcstore::{SrcstoreState, router};

pub(crate) struct Fixture {
    pg: TestDb,
    app: Router,
    pub(crate) state: SrcstoreState,
    _root: tempfile::TempDir,
}

impl Fixture {
    pub(crate) async fn start_with(configure: impl FnOnce(SrcstoreState) -> SrcstoreState) -> Self {
        let pg = TestDb::start().await;
        let db = pg.db();
        let shard = |kind| NewStorageShard {
            kind,
            name: "main",
            internal_url: "http://localhost",
            external_url: "http://localhost/worker",
            default: ShardDefault::Promote,
        };
        let src = support::register(db, shard(ShardKind::Src)).await;
        support::register(db, shard(ShardKind::Repo)).await;
        let endpoint = PgShardCatalog::new(db.clone())
            .endpoints()
            .await
            .expect("read registered shards")
            .into_iter()
            .find(|endpoint| endpoint.id == ShardId(src.id))
            .expect("find the source endpoint");
        let root = tempfile::tempdir().expect("create isolated volume root");
        let volume = Volume::open(
            root.path(),
            VolumeIdentity::new("src", src.id),
            VolumeOptions::default(),
        )
        .await
        .expect("open source volume");
        let keyring = CapabilityKeyring::from_pem_entries(std::iter::empty::<(&str, &str)>())
            .expect("service-only fixture uses no worker keys");
        let state = configure(
            SrcstoreState::new(
                volume,
                &endpoint,
                db.clone(),
                support::authenticator(keyring),
            )
            .expect("initialize source shard"),
        );
        Self {
            pg,
            app: router(state.clone()),
            state,
            _root: root,
        }
    }

    pub(crate) async fn close(self) {
        drop((self.app, self.state));
        self.pg.close().await;
    }

    pub(crate) fn db(&self) -> &Db {
        self.pg.db()
    }

    pub(crate) async fn project(&self, name: &str, prjconf: Option<&str>) -> Project {
        let mut tx = self.db().pool().begin().await.expect("begin project setup");
        let project = PgProjects
            .create(&mut tx, &name.parse().expect("valid project name"))
            .await
            .expect("create project");
        if let Some(content) = prjconf {
            PgProjectConfigs
                .commit(
                    &mut tx,
                    project.id,
                    NewProjectConfig {
                        content,
                        user_login: &"tester".parse().expect("valid login"),
                        comment: None,
                        request_id: None,
                    },
                )
                .await
                .expect("commit fixture prjconf");
        }
        tx.commit().await.expect("commit project setup");
        project
    }

    pub(crate) async fn package(&self, project: &Project, name: &PackageName) -> Package {
        let mut tx = self.db().pool().begin().await.expect("begin package setup");
        let package = PgPackages
            .create(&mut tx, project.id, name)
            .await
            .expect("create package");
        tx.commit().await.expect("commit package setup");
        package
    }

    pub(crate) async fn upload(
        &self,
        project: &Project,
        package: &Package,
        name: FileName,
        body: Body,
    ) -> CommitEntry {
        let encoded = encode_binary_name(&name);
        let uri = format!("/v1/src/{}/{}/{encoded}", project.name, package.name);
        let blob: BlobInfo = self
            .request(
                Method::PUT,
                &uri,
                body,
                &[StatusCode::CREATED, StatusCode::OK],
            )
            .await;
        CommitEntry {
            name,
            md5: blob.md5,
            hash: None,
        }
    }

    pub(crate) async fn commit(
        &self,
        project: &Project,
        package: &Package,
        target: CommitTarget,
        entries: Vec<CommitEntry>,
    ) -> (Option<Rev>, SrcMd5) {
        let uri = format!("/v1/package/{}/{}/commit", project.name, package.name);
        let request = PackageCommitRequest {
            files: CommitFiles::Full(entries),
            target,
            validate: false,
            user: "tester".parse().expect("valid login"),
            comment: None,
            request_id: None,
            expected_rev: None,
        };
        let response = self
            .request(
                Method::POST,
                &uri,
                Body::from(serde_json::to_vec(&request).expect("encode commit request")),
                &[StatusCode::OK],
            )
            .await;
        let PackageCommitResponse::Committed {
            revision, srcmd5, ..
        } = response
        else {
            panic!("{uri}: expected committed tree, got {response:?}");
        };
        (revision, srcmd5)
    }

    pub(crate) async fn history(&self, package: &Package) -> Vec<SourceRevision> {
        let mut conn = self
            .db()
            .pool()
            .acquire()
            .await
            .expect("checkout PostgreSQL connection");
        PgSources
            .history(&mut conn, package.id)
            .await
            .expect("read revision history")
    }

    pub(crate) async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        uri: &str,
        body: Body,
        statuses: &[StatusCode],
    ) -> T {
        let bytes = self.send(method, uri, body, statuses, 1024 * 1024).await;
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|error| panic!("{uri}: invalid srcstore response: {error}"))
    }

    pub(crate) async fn send(
        &self,
        method: Method,
        uri: &str,
        body: Body,
        statuses: &[StatusCode],
        limit: usize,
    ) -> Bytes {
        let content_type = if method == Method::POST {
            "application/json"
        } else {
            "application/octet-stream"
        };
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(AUTHORIZATION, format!("Bearer {}", support::SERVICE_TOKEN))
                    .header(CONTENT_TYPE, content_type)
                    .body(body)
                    .expect("construct srcstore request"),
            )
            .await
            .expect("serve srcstore request");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), limit)
            .await
            .expect("read srcstore response");
        assert!(
            statuses.contains(&status),
            "{uri}: {status} {}",
            String::from_utf8_lossy(&bytes),
        );
        bytes
    }
}
