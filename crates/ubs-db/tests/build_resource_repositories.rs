#![cfg(feature = "testing")]

use std::collections::BTreeSet;
use std::time::Duration;

use sqlx::{PgConnection, PgPool};
use tokio::time::{sleep, timeout};
use ubs_db::build::{BuildError, Target, policies};
use ubs_db::testing::TestDb;
use ubs_model::types::{ExecutionProviderPolicy, MultibuildName, ResourcePolicy};

struct Fixture {
    test: TestDb,
    target: Target,
    project: i64,
    package: i64,
    other_project: i64,
    other_package: i64,
    editor: i64,
}

impl Fixture {
    async fn start() -> Self {
        let test = TestDb::start().await;
        let (repository_id, project, package, other_project, other_package, editor) =
            sqlx::query_as(
                "WITH s AS (
                     INSERT INTO storage_shards (kind, name, internal_url, external_url)
                     VALUES ('src', 'main', 'https://src.example', 'https://src.example'),
                            ('repo', 'main', 'https://repo.example', 'https://repo.example')
                     RETURNING id, kind
                 ), p AS (
                     INSERT INTO projects (name, src_shard_id, repo_shard_id)
                     SELECT names.name, src.id, repo.id FROM s src CROSS JOIN s repo
                     CROSS JOIN (VALUES ('Build'), ('Other')) names(name)
                     WHERE src.kind = 'src' AND repo.kind = 'repo'
                     RETURNING id, name
                 ), r AS (
                     INSERT INTO repositories (project_id, name)
                     SELECT p.id, 'standard' FROM p WHERE p.name = 'Build'
                     RETURNING id, project_id
                 ), k AS (
                     INSERT INTO packages (project_id, name)
                     SELECT id, 'pkg' FROM p RETURNING id, project_id
                 ), u AS (
                     INSERT INTO users (login) VALUES ('editor') RETURNING id
                 )
                 SELECT r.id, r.project_id, k.id, p.id, other.id, u.id
                 FROM r JOIN k USING (project_id)
                 JOIN p ON p.name = 'Other'
                 JOIN k other ON other.project_id = p.id
                 CROSS JOIN u",
            )
            .fetch_one(test.db().pool())
            .await
            .expect("seed projects, packages, repository and editor");
        Self {
            test,
            target: Target {
                repository_id,
                arch: "x86_64".parse().expect("valid architecture"),
            },
            project,
            package,
            other_project,
            other_package,
            editor,
        }
    }

    fn pool(&self) -> &PgPool {
        self.test.db().pool()
    }
}

async fn pid(conn: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .expect("read transaction backend ID")
}

async fn wait_for_blocker(pool: &PgPool, blocker: i32, blocked: i32) {
    timeout(Duration::from_secs(5), async {
        while !sqlx::query_scalar::<_, bool>("SELECT $1 = ANY(pg_blocking_pids($2))")
            .bind(blocker)
            .bind(blocked)
            .fetch_one(pool)
            .await
            .expect("inspect row lock wait")
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("reader or writer must wait for the first transaction");
}

#[tokio::test]
async fn policy_merge_uses_only_the_live_destination_package() {
    let fixture = Fixture::start().await;
    let pool = fixture.pool();
    let mut tx = pool.begin().await.expect("begin policy setup");
    for capability in ["avx512", "gpu"] {
        assert!(
            policies::register_capability(&mut tx, capability)
                .await
                .expect("register capability")
        );
    }
    let project = ResourcePolicy {
        execution_provider: Some(ExecutionProviderPolicy::Kvm),
        worker_pool: Some("default".into()),
        capabilities: BTreeSet::from(["avx512".into()]),
        max_jobs: Some(8),
        cap_cpu: Some(8000),
        cap_memory: Some(1000),
        cap_disk: Some(3000),
    };
    let package = ResourcePolicy {
        execution_provider: Some(ExecutionProviderPolicy::Auto),
        worker_pool: Some("fast".into()),
        capabilities: BTreeSet::from(["gpu".into()]),
        max_jobs: Some(16),
        cap_cpu: Some(4000),
        cap_memory: None,
        cap_disk: Some(6000),
    };
    policies::write(&mut tx, fixture.project, None, &project, fixture.editor)
        .await
        .expect("write project override");
    policies::write(
        &mut tx,
        fixture.project,
        Some(fixture.package),
        &package,
        fixture.editor,
    )
    .await
    .expect("write package override");
    policies::write(
        &mut tx,
        fixture.other_project,
        Some(fixture.other_package),
        &ResourcePolicy {
            worker_pool: Some("foreign".into()),
            ..ResourcePolicy::default()
        },
        fixture.editor,
    )
    .await
    .expect("write same-name package's override in a different project");
    assert!(matches!(
        policies::unregister_capability(&mut tx, "gpu").await,
        Err(BuildError::Conflict)
    ));
    assert!(matches!(
        policies::write(
            &mut tx,
            fixture.project,
            Some(fixture.other_package),
            &package,
            fixture.editor,
        )
        .await,
        Err(BuildError::InvalidInput)
    ));
    tx.commit()
        .await
        .expect("commit project and package policy");

    let mut conn = pool.acquire().await.expect("acquire lookup connection");
    let flavor: MultibuildName = "pkg:flavor".parse().expect("valid flavored package");
    let missing = "not-present".parse().expect("valid missing package name");
    let keys = [
        (fixture.target.repository_id, &missing),
        (fixture.target.repository_id, &flavor),
    ];
    let mut effective = policies::load_effective_batch(&mut conn, &keys)
        .await
        .expect("load merged policies");
    let merged = effective.pop().expect("effective flavor policy");
    let project_only = effective.pop().expect("effective project policy");
    assert_eq!(merged.execution_provider, ExecutionProviderPolicy::Auto);
    assert_eq!(
        project_only.execution_provider,
        ExecutionProviderPolicy::Kvm
    );
    assert_eq!(merged.worker_pool.as_deref(), Some("fast"));
    assert_eq!(
        merged.capabilities,
        BTreeSet::from(["avx512".into(), "gpu".into()])
    );
    assert_eq!(merged.max_jobs, Some(8));
    assert_eq!(merged.cap_cpu, Some(4000));
    assert_eq!(merged.cap_memory, Some(1000));
    assert_eq!(merged.cap_disk, Some(3000));
    assert_eq!(project_only.worker_pool.as_deref(), Some("default"));

    let error = sqlx::query(
        "INSERT INTO resource_policies (project_id, package_id, updated_by) VALUES ($1, $2, $3)",
    )
    .bind(fixture.project)
    .bind(fixture.other_package)
    .bind(fixture.editor)
    .execute(&mut *conn)
    .await
    .expect_err("database must reject cross-project package policies");
    assert_eq!(
        error
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("23503")
    );

    sqlx::query("UPDATE packages SET deleted_at = clock_timestamp() WHERE id = $1")
        .bind(fixture.package)
        .execute(&mut *conn)
        .await
        .expect("soft delete the target package");
    assert_eq!(
        policies::load_effective_batch(&mut conn, &keys)
            .await
            .expect("load effective policy after soft delete"),
        [project_only.clone(), project_only],
        "neither a deleted target package nor a same-name foreign package applies",
    );
    drop(conn);
    fixture.test.close().await;
}

#[tokio::test]
async fn execution_provider_policies_round_trip_and_unset_packages_inherit() {
    use ExecutionProviderPolicy::{Auto, K8sKata, K8sUserns, Kvm, Podman};

    let fixture = Fixture::start().await;
    let mut tx = fixture.pool().begin().await.expect("begin policy setup");
    let package_id = Some(fixture.package);
    let name = "pkg".parse().expect("valid package name");
    let keys = [(fixture.target.repository_id, &name)];

    policies::write(
        &mut tx,
        fixture.project,
        None,
        &ResourcePolicy {
            execution_provider: Some(Kvm),
            ..ResourcePolicy::default()
        },
        fixture.editor,
    )
    .await
    .expect("set an explicit project provider");

    for (provider, persisted) in [
        (Some(Auto), Some("auto")),
        (Some(Kvm), Some("kvm")),
        (Some(Podman), Some("podman")),
        (Some(K8sUserns), Some("k8s-userns")),
        (Some(K8sKata), Some("k8s-kata")),
        (None, None),
    ] {
        policies::write(
            &mut tx,
            fixture.project,
            package_id,
            &ResourcePolicy {
                execution_provider: provider,
                ..ResourcePolicy::default()
            },
            fixture.editor,
        )
        .await
        .expect("replace the package provider");

        let stored: Option<String> = sqlx::query_scalar(
            "SELECT execution_provider FROM resource_policies
             WHERE project_id = $1 AND package_id = $2",
        )
        .bind(fixture.project)
        .bind(package_id)
        .fetch_one(&mut *tx)
        .await
        .expect("read the stored provider");
        assert_eq!(stored.as_deref(), persisted);

        let effective = policies::load_effective_batch(&mut tx, &keys)
            .await
            .expect("read the effective provider");
        assert_eq!(effective[0].execution_provider, provider.unwrap_or(Kvm));
    }

    tx.commit().await.expect("commit provider writes");
    fixture.test.close().await;
}

#[tokio::test]
async fn locked_policy_decisions_see_concurrent_creation_and_deletion() {
    let fixture = Fixture::start().await;
    let pool = fixture.pool();
    let policy = ResourcePolicy {
        execution_provider: Some(ExecutionProviderPolicy::Kvm),
        ..ResourcePolicy::default()
    };
    let mut writer = pool.begin().await.expect("begin policy creation");
    assert!(
        policies::read_locked(&mut writer, fixture.project, None)
            .await
            .expect("lock a scope with no override")
            .0
            .is_none()
    );
    policies::write(&mut writer, fixture.project, None, &policy, fixture.editor)
        .await
        .expect("create previously absent override");
    let mut reader = pool
        .begin()
        .await
        .expect("begin concurrent package decision");
    let (blocker, blocked) = (pid(&mut writer).await, pid(&mut reader).await);
    let (created, ()) = tokio::join!(
        policies::read_locked(&mut reader, fixture.project, Some(fixture.package)),
        async {
            wait_for_blocker(pool, blocker, blocked).await;
            writer.commit().await.expect("commit creation");
        },
    );
    let (created, package) = created.expect("read after creation");
    assert_eq!(created.expect("see committed override").policy, policy);
    assert!(package.is_none());
    assert!(
        policies::delete(&mut reader, fixture.project, None)
            .await
            .expect("delete the project override")
    );
    let mut follower = pool
        .begin()
        .await
        .expect("begin decision concurrent with delete");
    let blocked = pid(&mut follower).await;
    let (deleted, ()) = tokio::join!(
        policies::read_locked(&mut follower, fixture.project, Some(fixture.package)),
        async {
            wait_for_blocker(pool, pid(&mut reader).await, blocked).await;
            reader.commit().await.expect("commit deletion");
        },
    );
    assert_eq!(deleted.expect("read after deletion"), (None, None));
    follower.rollback().await.expect("end decision transaction");
    fixture.test.close().await;
}

#[tokio::test]
async fn unlocked_policy_reads_keep_their_snapshot() {
    let fixture = Fixture::start().await;
    let pool = fixture.pool();
    let project = fixture.project;
    let package = Some(fixture.package);
    let other_package = Some(fixture.other_package);
    let policy = |max_jobs| ResourcePolicy {
        max_jobs: Some(max_jobs),
        ..ResourcePolicy::default()
    };

    let mut seed = pool.begin().await.expect("begin policy setup");
    for (project, package, max_jobs) in [
        (project, None, 2),
        (project, package, 3),
        (fixture.other_project, other_package, 6),
    ] {
        policies::write(
            &mut seed,
            project,
            package,
            &policy(max_jobs),
            fixture.editor,
        )
        .await
        .expect("seed scope override");
    }
    seed.commit().await.expect("commit initial overrides");

    let mut writer = pool.begin().await.expect("begin policy update");
    let baseline = policies::read_locked(&mut writer, project, package)
        .await
        .expect("lock project and package");
    for (package, max_jobs) in [(None, 4), (package, 5)] {
        policies::write(
            &mut writer,
            project,
            package,
            &policy(max_jobs),
            fixture.editor,
        )
        .await
        .expect("update scope override");
    }

    let snapshot_sql = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";
    let mut reader = pool.begin_with(snapshot_sql).await.expect("begin snapshot");
    let before = timeout(
        Duration::from_secs(5),
        policies::read(&mut reader, project, package),
    )
    .await
    .expect("snapshot read must not wait on the writer")
    .expect("read both overrides while writer holds locks");
    assert_eq!(before, baseline);
    let (old_project, old_package) = (&before.0, &before.1);
    let old_project = old_project.as_ref().expect("old project override");
    let old_package = old_package.as_ref().expect("old package override");
    assert_eq!(old_project.policy, policy(2));
    assert_eq!(old_package.policy, policy(3));
    assert_eq!(old_project.updated_by, fixture.editor);
    assert_eq!(old_package.updated_by, fixture.editor);

    writer.commit().await.expect("commit new overrides");
    assert_eq!(
        policies::read(&mut reader, project, package)
            .await
            .expect("reread original snapshot"),
        before
    );
    reader.commit().await.expect("end original snapshot");

    let mut fresh = pool
        .begin_with(snapshot_sql)
        .await
        .expect("begin new snapshot");
    let (new_project, new_package) = policies::read(&mut fresh, project, package)
        .await
        .expect("read updated overrides");
    assert_eq!(
        new_project.as_ref().expect("new project override").policy,
        policy(4)
    );
    assert_eq!(new_package.expect("new package override").policy, policy(5));
    assert_eq!(
        policies::read(&mut fresh, project, None)
            .await
            .expect("read project only"),
        (new_project, None)
    );
    let (other_project, other_package) =
        policies::read(&mut fresh, fixture.other_project, other_package)
            .await
            .expect("read package without a project override");
    assert!(other_project.is_none());
    assert_eq!(
        other_package.expect("other package override").policy,
        policy(6)
    );
    fresh.commit().await.expect("end new snapshot");
    fixture.test.close().await;
}
