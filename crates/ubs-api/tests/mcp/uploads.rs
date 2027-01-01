use std::sync::Arc;

use base64::prelude::{BASE64_STANDARD, Engine as _};
use reqwest::{Client, Response, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ubs_backend::{Backend, testing::TestRepoShard};
use ubs_db::testing::TestDb;
use ubs_model::types::GlobalRole;

use super::{Fixture, MCP_AUDIENCE, writes::assert_stale_revision};

struct Writes<'a> {
    fixture: &'a Fixture,
    client: Client,
    token: String,
}

impl<'a> Writes<'a> {
    fn new(fixture: &'a Fixture) -> Self {
        Self {
            fixture,
            client: fixture.tls.client(Some(fixture.tls.identity())),
            token: fixture.token(json!(MCP_AUDIENCE)),
        }
    }

    async fn call(&self, tool: &str, action: &str, args: &Value) -> Response {
        let response = self
            .client
            .post(format!(
                "{}/internal/mcp/v1/rw/write/{tool}/{action}",
                self.fixture.url
            ))
            .bearer_auth(&self.token)
            .json(args)
            .send()
            .await
            .expect("internal write");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        response
    }

    async fn artifact_version(&self) -> String {
        let response = self
            .fixture
            .read(
                &self.client,
                "/internal/mcp/v1/ro/read/ubs_artifact_read/repository_uploads?project=UploadArtifacts&repository=standard&arch=x86_64",
                &self.token,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let data: Value = response.json().await.expect("repository validator");
        data["data"]["etag"]
            .as_str()
            .expect("repository ETag")
            .to_owned()
    }
}

#[tokio::test]
async fn source_bytes_preserve_binary_content_and_require_a_current_commit_baseline() {
    const PROJECT: &str = "/source/UploadSources/_meta";
    const FILE: &str = "/source/UploadSources/demo/note";
    const CONTENT: &[u8] = b"\0\xff\r\n";
    let fixture = Fixture::start_with_source_store(true).await;
    fixture
        .put_project_as_admin(
            PROJECT,
            r#"<project><person userid="alice" role="maintainer"/></project>"#,
        )
        .await;
    fixture
        .put_source("/source/UploadSources/demo/_meta", "<package/>")
        .await;
    let writes = Writes::new(&fixture);
    let tool = "ubs_source_write";
    let args = json!({
        "project":"UploadSources", "package":"demo", "file":"note",
        "body_base64":BASE64_STANDARD.encode(CONTENT),
    });
    let response = writes.call(tool, "upload_source_blob", &args).await;
    assert_eq!(response.status(), StatusCode::OK);
    let blob: Value = response.json().await.expect("blob receipt");
    let digest = axum::body::Bytes::copy_from_slice(&Sha256::digest(CONTENT));
    assert_eq!(blob["data"]["sha256"], format!("{digest:x}"));
    assert_eq!(blob["data"]["size"], CONTENT.len());

    let missing = writes.call(tool, "put_file", &args).await;
    assert_eq!(missing.status(), StatusCode::PRECONDITION_REQUIRED);
    let mut args = args;
    args["if_match"] = json!("\"0\"");
    let response = writes.call(tool, "put_file", &args).await;
    assert_eq!(response.status(), StatusCode::OK);
    let committed: Value = response.json().await.expect("commit receipt");
    assert_eq!(committed["data"]["revision"], 1);
    assert_eq!(fixture.get_source(FILE).await.as_ref(), CONTENT);

    let stale = writes.call(tool, "put_file", &args).await;
    assert_stale_revision(stale, "stale_revision", "\"1\"").await;

    let mut text = json!({
        "project":"UploadSources", "package":"demo", "file":"note",
        "if_match":"\"1\"", "body":"inline ✓\n",
    });
    let response = writes.call(tool, "put_file", &text).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        fixture.get_source(FILE).await.as_ref(),
        "inline ✓\n".as_bytes()
    );

    fixture
        .put_project_as_admin(
            PROJECT,
            r#"<project><person userid="builder" role="maintainer"/><access><disable/></access></project>"#,
        )
        .await;
    text["if_match"] = json!("\"2\"");
    assert_eq!(
        writes.call(tool, "put_file", &text).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn repository_file_mutations_compare_the_shard_validator() {
    let db = TestDb::start().await;
    let repo = TestRepoShard::start(db.db()).await;
    let fixture = Fixture::start_on(db, true, None, |api, db| {
        let backend = Backend::connect(db.db().clone(), repo.token_path()).expect("repo backend");
        api.with_repository_uploads(Arc::new(backend))
    })
    .await;
    fixture
        .put_project_as_admin(
            "/source/UploadArtifacts/_meta",
            r#"<project><person userid="alice" role="maintainer"/><repository name="standard"><arch>x86_64</arch></repository></project>"#,
        )
        .await;
    fixture.set_roles(&[GlobalRole::Admin]).await;
    let writes = Writes::new(&fixture);
    let tool = "ubs_artifact_write";
    let empty = writes.artifact_version().await;
    assert_eq!(empty, "\"0\"");
    let mut args = json!({
        "project":"UploadArtifacts", "repository":"standard", "arch":"x86_64",
        "file":"artifact.rpm", "if_match":empty,
    });
    let mut invalid = args.clone();
    invalid["body_base64"] = json!("invalid!");
    assert_eq!(
        writes.call(tool, "repository_put", &invalid).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(writes.artifact_version().await, empty);

    let mut put = args.clone();
    put["body_base64"] = json!(BASE64_STANDARD.encode(b"artifact contents"));
    let response = writes.call(tool, "repository_put", &put).await;
    assert_eq!(response.status(), StatusCode::OK);
    let result: Value = response.json().await.expect("repository receipt");
    let updated = writes.artifact_version().await;
    assert_ne!(updated, empty);
    assert_eq!(result["revision"], updated);

    let stale = writes.call(tool, "repository_delete", &args).await;
    assert_stale_revision(stale, "precondition_failed", &updated).await;
    assert_eq!(writes.artifact_version().await, updated);
    args["if_match"] = json!(updated);
    let deleted = writes.call(tool, "repository_delete", &args).await;
    assert_eq!(deleted.status(), StatusCode::OK);
    assert_eq!(writes.artifact_version().await, empty);
}
