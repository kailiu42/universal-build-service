#![cfg(feature = "testing")]

use serde_json::Value;
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use ubs_db::{migrate, testing::TestDb};

#[tokio::test]
async fn fresh_database_has_no_retired_mcp_objects() {
    let fixture = TestDb::start().await;
    assert_retired_objects_absent(fixture.db().pool()).await;
}

#[tokio::test]
async fn upgrade_removes_mcp_state_without_changing_tokens_audit_or_sources() {
    static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
    const BASELINE: i64 = 20261229000900;
    let fixture = TestDb::empty().await;
    let db = fixture.db();
    let pool = db.pool();
    MIGRATOR
        .run_to(BASELINE, pool)
        .await
        .expect("migrate to the last schema with MCP state");

    sqlx::query(
        r#"WITH owner AS (
               INSERT INTO users (login) VALUES ('mcp-owner') RETURNING id
           ), shards AS (
               INSERT INTO storage_shards (kind, name, internal_url, external_url)
               VALUES ('src', 'source', 'https://src.test', 'https://src.test'),
                      ('repo', 'results', 'https://repo.test', 'https://repo.test')
               RETURNING id, kind
           ), project AS (
               INSERT INTO projects (name, src_shard_id, repo_shard_id)
               SELECT 'McpRetirement', src.id, repo.id FROM shards src, shards repo
               WHERE src.kind = 'src' AND repo.kind = 'repo'
               RETURNING id
           ), pkg AS (
               INSERT INTO packages (project_id, name)
               SELECT id, 'source' FROM project RETURNING id
           ), token AS (
               INSERT INTO trigger_tokens
                   (owner_id, package_id, operation, description, digest, ciphertext, nonce, key_id)
               SELECT owner.id, pkg.id, 'rebuild', 'durable token',
                      decode(repeat('01', 32), 'hex'), decode('ab', 'hex'),
                      decode(repeat('02', 12), 'hex'), 'test-key'
               FROM owner, pkg RETURNING id, owner_id, package_id, digest
           ), invocation AS (
               INSERT INTO trigger_invocations
                   (token_id, package_id, started_at, finished_at, result)
               SELECT id, package_id, now(), now(), 'succeeded' FROM token
           ), policy AS (
               INSERT INTO scc_project_policy (project_id, revision, effective_revision, options)
               SELECT id, 1, 1, '{}' FROM project RETURNING project_id
           ), audit AS (
               INSERT INTO scc_project_policy_audit
                   (project_id, revision, actor, before_options, after_options)
               SELECT project_id, 1, 'mcp-owner', '{}', '{}' FROM policy
           ), handoff AS (
               INSERT INTO mcp_handoffs
                   (id, subject_id, purpose, tool, action, digest, summary, token_id,
                    state, created_at, expires_at, authorized_at)
               SELECT gen_random_uuid(), owner_id, 'trigger', 'ubs_token_write', 'trigger',
                      digest, '{}', id, 'authorized', now(), now() + interval '1 hour', now()
               FROM token
           ), confirmation AS (
               INSERT INTO mcp_confirmations
                   (subject_id, tool, action, digest, created_at, expires_at, consumed_at)
               SELECT owner_id, 'ubs_build_write', 'rebuild', digest, now(),
                      now() + interval '1 hour', now() FROM token
           ), upload AS (
               INSERT INTO mcp_upload_sessions
                   (subject_id, tool, action, target_digest, size, sha256, received,
                    state, claim_attempt, completing_until, created_at, expires_at)
               SELECT owner_id, 'ubs_source_write', 'upload', digest, 1,
                      sha256(decode('00', 'hex')), 1, 'completing', 1,
                      now() + interval '1 minute', now(), now() + interval '1 hour'
               FROM token RETURNING id, sha256
           )
           INSERT INTO mcp_upload_chunks (upload_id, "offset", len, sha256, data)
           SELECT id, 0, 1, sha256, decode('00', 'hex') FROM upload"#,
    )
    .execute(pool)
    .await
    .expect("seed an authorized handoff, consumed confirmation, active upload, and durable rows");

    let before = durable_rows(pool).await;
    migrate::run(db).await.expect("apply MCP retirement");
    assert_retired_objects_absent(pool).await;
    assert_eq!(durable_rows(pool).await, before);
}

async fn assert_retired_objects_absent(pool: &PgPool) {
    let remaining: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM unnest(ARRAY[
             'mcp_upload_chunks', 'mcp_upload_sessions', 'mcp_confirmations', 'mcp_handoffs'
         ]) AS retired(name) WHERE to_regclass(name) IS NOT NULL
         UNION ALL
         SELECT 'ubs_dev_diagnostics' WHERE to_regnamespace('ubs_dev_diagnostics') IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .expect("inspect remaining database objects");
    assert!(
        remaining.is_empty(),
        "retired objects remain: {remaining:?}"
    );
}

async fn durable_rows(pool: &PgPool) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_array(owner, project, pkg, token, invocation, audit)
         FROM users owner
         JOIN trigger_tokens token ON token.owner_id = owner.id
         JOIN trigger_invocations invocation ON invocation.token_id = token.id
         JOIN packages pkg ON pkg.id = token.package_id
         JOIN projects project ON project.id = pkg.project_id
         JOIN scc_project_policy_audit audit ON audit.project_id = project.id
         WHERE owner.login = 'mcp-owner'",
    )
    .fetch_one(pool)
    .await
    .expect("read the owner, sources, operation token, invocation, and SCC audit")
}
