#![cfg(feature = "testing")]

use serde_json::{Value, json};
use sqlx::{PgPool, migrate::Migrator};
use tokio::sync::Barrier;
use ubs_db::build::{
    Target,
    scc::{SccError, ledger, policy},
};
use ubs_db::testing::TestDb;
use ubs_model::events::{Event, EventPayload, SccPolicyChangedV1};
use ubs_model::scc::{EffectivePolicy, OnLimit, PolicyMode, PolicyOptions, PolicyRevision};
use ubs_model::types::Login;

#[tokio::test]
async fn policy_changes_audit_explicit_settings_and_emit_only_committed_effective_changes() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    add_shards(pool).await;
    let project_id = add_project(pool, "Factory").await;
    let other_project = add_project(pool, "Other").await;
    let author: Login = "maintainer".parse().expect("valid actor");
    let reset_actor: Login = "release-admin".parse().expect("valid actor");
    let baseline = policy::get_policy(pool, project_id).await.unwrap();
    assert_eq!(baseline.revision, PolicyRevision(0));
    assert_eq!(baseline.explicit, PolicyOptions::default());
    assert_eq!(baseline.effective, EffectivePolicy::default());

    let changed_json = json!({"mode": "bounded", "max_waves": 16, "on_limit": "discard"});
    let changed: PolicyOptions = serde_json::from_value(changed_json.clone()).unwrap();
    let mut tx = pool.begin().await.unwrap();
    policy::write_policy(
        &mut tx,
        project_id,
        baseline.revision,
        changed.clone(),
        &author,
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        policy::get_policy(pool, project_id).await.unwrap(),
        baseline
    );
    assert!(policy_events(pool).await.is_empty());

    let explicit_json = json!({"mode": "legacy", "required_local_producers": []});
    let explicit: PolicyOptions = serde_json::from_value(explicit_json.clone()).unwrap();
    let mut tx = pool.begin().await.unwrap();
    let staged = policy::write_policy(
        &mut tx,
        project_id,
        baseline.revision,
        explicit.clone(),
        &author,
    )
    .await
    .unwrap();
    assert_eq!(staged.revision, PolicyRevision(1));
    assert_eq!(staged.explicit, explicit);
    assert_eq!(staged.effective, baseline.effective);
    tx.commit().await.unwrap();
    assert!(policy_events(pool).await.is_empty());

    let mut tx = pool.begin().await.unwrap();
    let updated = policy::write_policy(
        &mut tx,
        project_id,
        staged.revision,
        changed.clone(),
        &author,
    )
    .await
    .unwrap();
    assert_eq!(updated.revision, PolicyRevision(2));
    assert_eq!(updated.effective.mode, PolicyMode::Bounded);
    assert_eq!(updated.effective.max_waves.get(), 16);
    assert_eq!(updated.effective.on_limit, OnLimit::Discard);
    let repeated = policy::write_policy(&mut tx, project_id, updated.revision, changed, &author)
        .await
        .unwrap();
    assert_eq!(repeated, updated);
    tx.commit().await.unwrap();
    assert_eq!(policy::get_policy(pool, project_id).await.unwrap(), updated);
    assert_eq!(
        policy::get_policy(pool, other_project).await.unwrap(),
        baseline
    );

    let mut tx = pool.begin().await.unwrap();
    let reset = policy::reset_policy(&mut tx, project_id, updated.revision, &reset_actor)
        .await
        .unwrap();
    assert_eq!(reset.revision, PolicyRevision(3));
    assert_eq!(reset.explicit, baseline.explicit);
    assert_eq!(reset.effective, baseline.effective);
    assert_eq!(
        policy::reset_policy(&mut tx, project_id, reset.revision, &author)
            .await
            .unwrap(),
        reset,
    );
    assert!(matches!(
        policy::reset_policy(&mut tx, project_id, baseline.revision, &author).await,
        Err(SccError::Conflict)
    ));
    tx.commit().await.unwrap();
    assert_eq!(policy::get_policy(pool, project_id).await.unwrap(), reset);

    let audit: Vec<(i64, String, Value, Value)> = sqlx::query_as(
        "SELECT revision, actor, before_options, after_options FROM scc_project_policy_audit
         WHERE project_id = $1 ORDER BY revision",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        audit,
        [
            (1, author.to_string(), json!({}), explicit_json.clone()),
            (2, author.to_string(), explicit_json, changed_json.clone()),
            (3, reset_actor.to_string(), changed_json, json!({})),
        ]
    );
    let project = "Factory".parse().unwrap();
    assert_eq!(
        policy_events(pool).await,
        [
            Event::SccPolicyChangedV1(SccPolicyChangedV1::new(
                project_id,
                project,
                updated.revision,
            )),
            Event::SccPolicyChangedV1(SccPolicyChangedV1::new(
                project_id,
                "Factory".parse().unwrap(),
                reset.revision,
            )),
        ]
    );

    sqlx::query("UPDATE projects SET deleted_at = now() WHERE id = $1")
        .bind(project_id)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        policy::get_policy(pool, project_id).await,
        Err(SccError::InvalidInput)
    ));
    let replacement = add_project(pool, "Factory").await;
    assert_ne!(replacement, project_id);
    assert_eq!(
        policy::get_policy(pool, replacement).await.unwrap(),
        baseline
    );
    db.close().await;
}

#[tokio::test]
async fn concurrent_first_writes_have_one_winner_and_validate_exact_project_targets() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    add_shards(pool).await;
    let project_id = add_project(pool, "Factory").await;
    let other = add_project(pool, "Other").await;
    add_target(pool, project_id, "standard").await;
    add_target(pool, other, "private").await;
    let actor: Login = "test-maintainer".parse().unwrap();

    let mut tx = pool.begin().await.unwrap();
    for target in [
        "Other/private/x86_64",
        "Factory/private/x86_64",
        "Factory/standard/aarch64",
    ] {
        let options = serde_json::from_value(json!({
            "required_local_producers": [{"producer": "example", "target": target}]
        }))
        .unwrap();
        assert!(matches!(
            policy::write_policy(&mut tx, project_id, PolicyRevision(0), options, &actor).await,
            Err(SccError::InvalidInput)
        ));
    }
    tx.commit().await.unwrap();

    let barrier = Barrier::new(2);
    let first_write = |mode| {
        let barrier = &barrier;
        let actor = &actor;
        async move {
            let explicit = serde_json::from_value(json!({
                "mode": mode,
                "max_waves": 1,
                "required_local_producers": [{
                    "producer": "example:libs",
                    "target": "Factory/standard/x86_64"
                }]
            }))
            .unwrap();
            let mut tx = pool.begin().await.unwrap();
            barrier.wait().await;
            let result =
                policy::write_policy(&mut tx, project_id, PolicyRevision(0), explicit, actor).await;
            tx.commit().await.unwrap();
            result
        }
    };
    let (first, second) = tokio::join!(first_write("observe"), first_write("bounded"));
    let winner = match (first, second) {
        (Ok(record), Err(SccError::Conflict)) | (Err(SccError::Conflict), Ok(record)) => record,
        other => panic!("expected one CAS winner, got {other:?}"),
    };
    assert_eq!(winner.revision, PolicyRevision(1));
    assert_eq!(winner.effective.max_waves.get(), 1);
    assert_eq!(winner.effective.on_limit, OnLimit::Held);
    assert_eq!(policy::get_policy(pool, project_id).await.unwrap(), winner);
    assert_eq!(
        policy_events(pool).await,
        [Event::SccPolicyChangedV1(SccPolicyChangedV1::new(
            project_id,
            "Factory".parse().unwrap(),
            winner.revision,
        ))]
    );
    db.close().await;
}

#[tokio::test]
async fn policy_migration_preserves_existing_projects_and_xml_jobs() {
    static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
    const PRE_POLICY: i64 = 20261229000100;
    const POLICY: i64 = 20261229000101;
    let db = TestDb::empty().await;
    let pool = db.db().pool();
    MIGRATOR.run_to(PRE_POLICY, pool).await.unwrap();
    add_shards(pool).await;
    let project_id = add_project(pool, "Legacy").await;
    let repository_id = add_target(pool, project_id, "standard").await;
    let buildinfo = "<buildinfo><arch>x86_64</arch></buildinfo>";
    sqlx::query(
        "INSERT INTO build_jobs (
             repository_id, arch, package_name, repo_shard_id, job_name, srcmd5,
             versrel, bcnt, buildinfo, epoch
         )
         SELECT $1, 'x86_64', 'example', repo_shard_id, 'example', repeat('0', 32),
                '1-1', 1, $2, 1
         FROM projects WHERE id = $3",
    )
    .bind(repository_id)
    .bind(buildinfo)
    .bind(project_id)
    .execute(pool)
    .await
    .unwrap();

    MIGRATOR.run_to(POLICY, pool).await.unwrap();
    assert_eq!(
        policy::get_policy(pool, project_id).await.unwrap(),
        policy::PolicyRecord::default()
    );
    let legacy_xml: String = sqlx::query_scalar(
        "SELECT buildinfo FROM build_jobs WHERE repository_id = $1 AND package_name = 'example'",
    )
    .bind(repository_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(legacy_xml, buildinfo);
    assert!(policy_events(pool).await.is_empty());
    db.close().await;
}

#[tokio::test]
async fn policy_cutover_drops_obsolete_roots_but_preserves_policy_versions_and_history() {
    static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
    const BEFORE_CUTOVER: i64 = 20261229000900;
    let db = TestDb::empty().await;
    let pool = db.db().pool();
    MIGRATOR.run_to(BEFORE_CUTOVER, pool).await.unwrap();
    add_shards(pool).await;
    let project = add_project(pool, "Factory").await;
    let repository_id = add_target(pool, project, "standard").await;
    let retained = json!({
        "mode": "bounded",
        "max_waves": 3,
        "on_limit": "discard",
        "required_local_producers": [{
            "producer": "example:libs",
            "target": "Factory/standard/x86_64"
        }]
    });
    let mut legacy = retained.clone();
    legacy["equivalence"] = json!("rpm-interface-v1");
    legacy["scope"] = json!("internal-and-downstream");
    legacy["internal_edges"] = json!([{
        "target": "Factory/standard/x86_64",
        "producer": "example:libs",
        "binary": "libexample1",
        "consumer": "example-client"
    }]);
    legacy["downstream_edges"] = json!([]);
    let before = json!({"scope": "internal"});
    sqlx::query(
        "WITH policy AS (
             INSERT INTO scc_project_policy (project_id, revision, effective_revision, options)
             VALUES ($1, 7, 5, $2) RETURNING project_id, revision, options
         )
         INSERT INTO scc_project_policy_audit
             (project_id, revision, actor, before_options, after_options, changed_at)
         SELECT project_id, revision, 'maintainer', $3, options, '2026-12-29T01:00:00Z'
         FROM policy",
    )
    .bind(project)
    .bind(&legacy)
    .bind(&before)
    .execute(pool)
    .await
    .unwrap();
    let actual = json!({"key": "actual", "sha256": "b".repeat(64), "size_bytes": 23});
    let run_id: i64 = sqlx::query_scalar(
        "WITH generation AS (
             INSERT INTO scc_generation
                 (repository_id, arch, policy_revision, effective_policy_revision, policy, wave_limit)
             VALUES ($1, 'x86_64', 7, 5, $2, 3) RETURNING id
         ), baseline AS (
             INSERT INTO scc_job_input (job_id, repository_id, arch, member, actual_ref)
             VALUES (1, $1, 'x86_64', 'example:libs', $3) RETURNING job_id
         ), suppression AS (
             INSERT INTO scc_suppression
                 (repository_id, arch, generation, member, baseline_job_id, comparison_key, differences_ref)
             SELECT $1, 'x86_64', generation.id, 'example:libs', baseline.job_id, 'comparison',
                    '{\"key\":\"old-differences\"}'::jsonb FROM generation, baseline
         )
         INSERT INTO scc_run (repository_id, arch, generation, component, graph_hash, wave)
         SELECT $1, 'x86_64', id, 'ring', 'graph', 1 FROM generation RETURNING scc_run.id",
    )
    .bind(repository_id)
    .bind(&legacy)
    .bind(&actual)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO binary_interface_evidence
             (binary_identity, algorithm, status, digest, evidence_key, evidence_sha256, evidence_size_bytes)
         VALUES (repeat('a', 64), 'rpm-interface/v1', 'verified', repeat('b', 64),
                 'old-evidence', repeat('c', 64), 13)",
    )
    .execute(pool)
    .await
    .unwrap();

    ubs_db::migrate::run(db.db()).await.unwrap();
    let record = policy::get_policy(pool, project).await.unwrap();
    assert_eq!(record.revision, PolicyRevision(7));
    assert_eq!(record.effective_revision, PolicyRevision(5));
    assert_eq!(serde_json::to_value(&record.explicit).unwrap(), retained);

    let target = Target {
        repository_id,
        arch: "x86_64".parse().unwrap(),
    };
    let mut conn = pool.acquire().await.unwrap();
    let run = ledger::read_run(&mut conn, &target, run_id)
        .await
        .unwrap()
        .expect("historical run still loads");
    assert_eq!(run.policy_revision, record.revision);
    assert_eq!(run.effective_policy_revision, record.effective_revision);
    assert_eq!(run.policy, record.effective);
    let frozen: Value = sqlx::query_scalar("SELECT policy FROM scc_generation WHERE id = $1")
        .bind(run.version.generation.0)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(frozen, legacy);
    drop(conn);

    let audit: Vec<(i64, String, Value, Value, bool)> = sqlx::query_as(
        "SELECT revision, actor, before_options, after_options, changed_at = '2026-12-29T01:00:00Z'
         FROM scc_project_policy_audit WHERE project_id = $1",
    )
    .bind(project)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(audit, [(7, "maintainer".to_owned(), before, legacy, true)]);
    assert!(policy_events(pool).await.is_empty());
    let input: Value = sqlx::query_scalar("SELECT actual_ref FROM scc_job_input WHERE job_id = 1")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(input, actual);
    let dropped: bool = sqlx::query_scalar(
        "SELECT to_regclass('binary_interface_evidence') IS NULL
            AND to_regclass('scc_suppression') IS NULL
            AND to_regclass('scc_root_evidence_idx') IS NULL
            AND to_regclass('scc_suppression_job_idx') IS NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(dropped);
    db.close().await;
}

async fn policy_events(pool: &PgPool) -> Vec<Event> {
    let rows: Vec<(i16, Value)> =
        sqlx::query_as("SELECT version, payload FROM events WHERE kind = $1 ORDER BY id")
            .bind(SccPolicyChangedV1::TYPE)
            .fetch_all(pool)
            .await
            .expect("load project policy outbox events");
    rows.into_iter()
        .map(|(version, payload)| {
            Event::decode(
                SccPolicyChangedV1::TYPE,
                version.try_into().expect("positive event schema version"),
                payload,
            )
            .expect("decode project policy event")
        })
        .collect()
}

async fn add_shards(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO storage_shards (kind, name, internal_url, external_url)
         VALUES ('src', 'source', 'https://src.test', 'https://src.test'),
                ('repo', 'results', 'https://repo.test', 'https://repo.test')",
    )
    .execute(pool)
    .await
    .expect("seed source and repository shards");
}

async fn add_project(pool: &PgPool, name: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO projects (name, src_shard_id, repo_shard_id)
         SELECT $1, s.id, r.id FROM storage_shards s, storage_shards r
         WHERE s.kind = 'src' AND s.name = 'source' AND r.kind = 'repo' AND r.name = 'results'
         RETURNING id",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("create project fixture")
}

async fn add_target(pool: &PgPool, project_id: i64, repository: &str) -> i64 {
    sqlx::query_scalar(
        "WITH repo AS (
             INSERT INTO repositories (project_id, name) VALUES ($1, $2) RETURNING id
         )
         INSERT INTO repository_architectures (repository_id, arch, position)
         SELECT id, 'x86_64', 0 FROM repo RETURNING repository_id",
    )
    .bind(project_id)
    .bind(repository)
    .fetch_one(pool)
    .await
    .expect("configure repository architecture")
}
