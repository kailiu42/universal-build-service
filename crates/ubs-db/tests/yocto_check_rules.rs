#![cfg(feature = "testing")]

use std::{collections::BTreeMap, time::Duration};

use sqlx::{PgPool, migrate::Migrator};
use ubs_db::{
    build::scheduling::{YoctoCheckRules, load_yocto_check_rules},
    source::meta::FlagSpec,
    testing::TestDb,
};
use ubs_model::types::{FlagKind, FlagState};

#[tokio::test]
async fn migration_drops_legacy_rules_without_copying_them_into_metadata() {
    static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
    let db = TestDb::empty().await;
    let pool = db.db().pool();
    MIGRATOR.run_to(20270101041203, pool).await.unwrap();
    seed_shards(pool).await;
    let project = create_project(pool, "Composition").await;
    sqlx::query("INSERT INTO yocto_projects (project_id, role) VALUES ($1, 'composition')")
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    let package = create_package(pool, project, "recipe").await;
    create_package(pool, project, "legacy-only").await;
    sqlx::query(
        "INSERT INTO yocto_package_check_rules (project_id, package_name, state, position)
         VALUES ($1, 'recipe', 'disable', 0), ($1, 'legacy-only', 'disable', 0)",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO flags (project_id, package_id, kind, state, position)
         VALUES ($1, NULL, 'check', 'disable', 0), ($1, $2, 'check', 'enable', 0)",
    )
    .bind(project)
    .bind(package)
    .execute(pool)
    .await
    .unwrap();

    MIGRATOR.run_to(20270101041204, pool).await.unwrap();
    let table_gone: bool =
        sqlx::query_scalar("SELECT to_regclass('yocto_package_check_rules') IS NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(table_gone);
    let mut conn = pool.acquire().await.unwrap();
    let rules = load_yocto_check_rules(&mut conn, project, &["recipe", "legacy-only"])
        .await
        .unwrap();
    assert_eq!(rules.project, [rule(FlagState::Disable, None)]);
    assert_eq!(
        rules.packages,
        BTreeMap::from([(
            "recipe".parse().unwrap(),
            vec![rule(FlagState::Enable, None)],
        )])
    );
    drop(conn);
    db.close().await;
}

#[tokio::test]
async fn check_rules_read_only_live_local_metadata_in_declaration_order() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    seed_shards(pool).await;
    let project = create_project(pool, "Composition").await;
    let linked = create_project(pool, "Linked").await;
    sqlx::query(
        "INSERT INTO project_links (project_id, linked_project_id, position) VALUES ($1, $2, 0)",
    )
    .bind(project)
    .bind(linked)
    .execute(pool)
    .await
    .unwrap();
    let recipe = create_package(pool, project, "recipe").await;
    let unrequested = create_package(pool, project, "unrequested").await;
    let deleted = create_package(pool, project, "deleted").await;
    create_package(pool, project, "no-rules").await;
    let foreign_recipe = create_package(pool, linked, "recipe").await;
    let foreign = create_package(pool, linked, "linked-only").await;
    sqlx::query("UPDATE packages SET deleted_at = now() WHERE id = $1")
        .bind(deleted)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO flags (project_id, package_id, kind, state, repository, position) VALUES
         ($1, NULL, 'check', 'disable', 'standard', 2),
         ($1, NULL, 'check', 'enable', NULL, 0),
         ($1, NULL, 'build', 'disable', NULL, 1),
         ($1, $2, 'check', 'enable', 'standard', 4),
         ($1, $2, 'check', 'disable', NULL, 1),
         ($1, $2, 'publish', 'disable', NULL, 0),
         ($1, $3, 'check', 'disable', NULL, 0),
         ($1, $4, 'check', 'disable', NULL, 0),
         ($5, $6, 'check', 'enable', NULL, 0),
         ($5, $7, 'check', 'enable', NULL, 0)",
    )
    .bind(project)
    .bind(recipe)
    .bind(unrequested)
    .bind(deleted)
    .bind(linked)
    .bind(foreign_recipe)
    .bind(foreign)
    .execute(pool)
    .await
    .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let requested = [
        "recipe",
        "deleted",
        "linked-only",
        "no-rules",
        "missing",
        "recipe",
    ];
    let rules = load_yocto_check_rules(&mut conn, project, &requested)
        .await
        .unwrap();
    assert_eq!(
        rules.project,
        [
            rule(FlagState::Enable, None),
            rule(FlagState::Disable, Some("standard")),
        ]
    );
    assert_eq!(
        rules.packages,
        BTreeMap::from([(
            "recipe".parse().unwrap(),
            vec![
                rule(FlagState::Disable, None),
                rule(FlagState::Enable, Some("standard")),
            ],
        )])
    );
    let project_only = load_yocto_check_rules(&mut conn, project, &[])
        .await
        .unwrap();
    assert_eq!(project_only.project, rules.project);
    assert!(project_only.packages.is_empty());

    sqlx::query("UPDATE projects SET deleted_at = now() WHERE id = $1")
        .bind(project)
        .execute(&mut *conn)
        .await
        .unwrap();
    for owner in [project, -1] {
        assert_eq!(
            load_yocto_check_rules(&mut conn, owner, &requested)
                .await
                .unwrap(),
            YoctoCheckRules::default()
        );
    }
    drop(conn);
    db.close().await;
}

#[tokio::test]
async fn project_and_package_flags_keep_one_snapshot_across_a_concurrent_commit() {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    seed_shards(pool).await;
    let project = create_project(pool, "Composition").await;
    let package = create_package(pool, project, "recipe").await;
    sqlx::query(
        "INSERT INTO flags (project_id, package_id, kind, state, position)
         VALUES ($1, NULL, 'check', 'enable', 0), ($1, $2, 'check', 'disable', 0)",
    )
    .bind(project)
    .bind(package)
    .execute(pool)
    .await
    .unwrap();

    // Pause the reader after its first statement has taken a snapshot, whichever
    // flag scope it reads first. A second statement would see the writer's commit.
    sqlx::raw_sql(
        "ALTER TABLE flags RENAME TO fixture_flags;
         CREATE FUNCTION wait_for_check_rules_writer() RETURNS boolean
         LANGUAGE sql VOLATILE AS 'SELECT true FROM pg_advisory_xact_lock(947186)';
         CREATE VIEW flags AS SELECT * FROM fixture_flags WHERE wait_for_check_rules_writer();",
    )
    .execute(pool)
    .await
    .unwrap();
    let mut writer = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(947186)")
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE fixture_flags SET state = CASE WHEN package_id IS NULL THEN 'disable' ELSE 'enable' END
         WHERE project_id = $1",
    )
    .bind(project)
    .execute(&mut *writer)
    .await
    .unwrap();
    let mut reader = pool.acquire().await.unwrap();
    let reader_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let pending =
        tokio::spawn(
            async move { load_yocto_check_rules(&mut reader, project, &["recipe"]).await },
        );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE pid = $1 AND locktype = 'advisory' AND NOT granted)",
            )
            .bind(reader_pid)
            .fetch_one(&mut *writer)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("reader reached the flag snapshot gate");
    writer.commit().await.unwrap();

    let old = pending.await.unwrap().unwrap();
    assert_eq!(old.project, [rule(FlagState::Enable, None)]);
    assert_eq!(old.packages["recipe"], [rule(FlagState::Disable, None)]);
    let mut conn = pool.acquire().await.unwrap();
    let new = load_yocto_check_rules(&mut conn, project, &["recipe"])
        .await
        .unwrap();
    assert_eq!(new.project, [rule(FlagState::Disable, None)]);
    assert_eq!(new.packages["recipe"], [rule(FlagState::Enable, None)]);
    drop(conn);
    db.close().await;
}

fn rule(state: FlagState, repository: Option<&str>) -> FlagSpec {
    FlagSpec {
        kind: FlagKind::Check,
        state,
        repository: repository.map(|name| name.parse().expect("valid fixture repository")),
        arch: None,
    }
}

async fn seed_shards(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO storage_shards (kind, name, internal_url, external_url) VALUES
         ('src', 'source', 'https://src.invalid', 'https://src.invalid'),
         ('repo', 'repo', 'https://repo.invalid', 'https://repo.invalid')",
    )
    .execute(pool)
    .await
    .expect("insert fixture storage shards");
}

async fn create_project(pool: &PgPool, name: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO projects (name, src_shard_id, repo_shard_id)
         VALUES ($1, (SELECT id FROM storage_shards WHERE kind = 'src'),
                 (SELECT id FROM storage_shards WHERE kind = 'repo')) RETURNING id",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("insert fixture project")
}

async fn create_package(pool: &PgPool, project: i64, name: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO packages (project_id, name) VALUES ($1, $2) RETURNING id")
        .bind(project)
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("insert fixture package")
}
