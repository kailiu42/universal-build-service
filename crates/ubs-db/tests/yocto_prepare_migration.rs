#![cfg(feature = "testing")]

use serde_json::Value;
use sqlx::{PgPool, migrate::Migrator};
use ubs_db::testing::TestDb;

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
const LEGACY: i64 = 20261229001000;
const PREPARE_JOBS: i64 = 20270101000000;
const PLAN_REVIEW: i64 = 20270101000004;
const PREPARE_BASELINE: i64 = 20270101000005;

#[tokio::test]
async fn upgrade_requeues_live_work_and_preserves_preparation_provenance() {
    let fixture = TestDb::empty().await;
    let pool = fixture.db().pool();
    MIGRATOR.run_to(LEGACY, pool).await.unwrap();
    seed_legacy_schema(pool).await;

    let (running, old_lease): (i64, i64) =
        sqlx::query_as("SELECT id, lease_id FROM yocto_tasks WHERE state = 'running'")
            .fetch_one(pool)
            .await
            .unwrap();
    let receipts: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(t) - ARRAY['lease_id', 'lease_expires_at', 'max_attempts']
         FROM yocto_tasks t WHERE state IN ('succeeded', 'failed') ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let old_provenance = linked_provenance(pool).await;
    let last_task: i64 = sqlx::query_scalar("SELECT max(id) FROM yocto_tasks")
        .fetch_one(pool)
        .await
        .unwrap();

    MIGRATOR.run_to(PREPARE_JOBS, pool).await.unwrap();

    let upgraded_receipts: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(p) - 'job_id' FROM yocto_preparation_state p
         WHERE state IN ('succeeded', 'failed') AND job_id IS NULL ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(upgraded_receipts, receipts);
    assert_eq!(linked_provenance(pool).await, old_provenance);

    assert_eq!(
        sqlx::query_as::<_, (String, String, i32, i32, i64)>(
            "SELECT p.kind, p.arch, p.attempt, j.max_attempts, j.epoch
             FROM yocto_preparation_state p JOIN build_jobs j ON j.id = p.job_id
             WHERE p.state = 'pending' AND j.state = 'scheduled' AND j.kind = 'yocto_prepare'
               AND j.lease_id IS NULL AND j.lease_expires_at IS NULL AND j.session_id IS NULL
               AND j.repo_shard_id = (SELECT id FROM storage_shards WHERE name = 'preferred')
               AND j.task_spec = (SELECT inputs FROM yocto_contexts c WHERE c.id = p.context_id)
             ORDER BY p.id",
        )
        .fetch_all(pool)
        .await
        .unwrap(),
        [
            ("resolve".to_owned(), "x86_64".to_owned(), 2, 3, 17), // refund the last running attempt
            ("resolve".to_owned(), "x86_64".to_owned(), 1, 3, 17),
            ("plan".to_owned(), "x86_64".to_owned(), 0, 3, 17),
            ("fetch".to_owned(), "aarch64".to_owned(), 0, 3, 1), // no prior scheduler election
        ],
    );
    assert_eq!(
        sqlx::query_as::<_, (String, String, i32)>(
            "SELECT pr.name, p.state, p.attempt
             FROM yocto_preparation_state p
             JOIN repositories r ON r.id = p.repository_id
             JOIN projects pr ON pr.id = r.project_id
             WHERE (p.arch = 'i586' OR pr.deleted_at IS NOT NULL) AND p.job_id IS NULL
             ORDER BY p.id",
        )
        .fetch_all(pool)
        .await
        .unwrap(),
        [
            ("Composition".to_owned(), "cancelled".to_owned(), 1),
            ("Deleted".to_owned(), "cancelled".to_owned(), 1),
        ],
    );
    let (job, replacement_attempt, replacement_lease): (i64, i32, i64) = sqlx::query_as(
        "UPDATE build_jobs SET state = 'dispatched', attempt = attempt + 1,
            lease_id = nextval('build_job_lease_seq'), lease_expires_at = now() + interval '1 hour',
            session_id = 'replacement'
         WHERE id = (SELECT job_id FROM yocto_preparations WHERE id = $1)
           AND state = 'scheduled' AND attempt < max_attempts
         RETURNING id, attempt, lease_id",
    )
    .bind(running)
    .fetch_one(pool)
    .await
    .expect("replace the invalidated final attempt under the shared queue");
    assert_eq!(replacement_attempt, 3);
    assert!(replacement_lease > old_lease);
    assert_eq!(
        task_state(pool, running).await,
        ("running".to_owned(), Some(job))
    );

    sqlx::query(
        "UPDATE build_jobs SET state = 'cancelled', lease_id = NULL,
            lease_expires_at = NULL, session_id = NULL WHERE id = $1",
    )
    .bind(job)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        task_state(pool, running).await,
        ("cancelled".to_owned(), Some(job))
    );
    sqlx::query("DELETE FROM build_jobs WHERE id = $1")
        .bind(job)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        task_state(pool, running).await,
        ("cancelled".to_owned(), None)
    );
    assert_eq!(linked_provenance(pool).await, old_provenance);

    let new_id: i64 = sqlx::query_scalar(
        "INSERT INTO yocto_preparations (kind, context_id, repository_id, arch, state)
         SELECT 'fetch', context_id, repository_id, arch, 'cancelled'
         FROM yocto_preparations WHERE id = $1
         RETURNING id",
    )
    .bind(running)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(new_id > last_task);
    fixture.close().await;
}

#[tokio::test]
async fn baseline_upgrade_cancels_an_unbound_fetch_without_claiming_the_current_plan() {
    let fixture = TestDb::empty().await;
    let pool = fixture.db().pool();
    MIGRATOR.run_to(LEGACY, pool).await.unwrap();
    seed_legacy_schema(pool).await;
    MIGRATOR.run_to(PLAN_REVIEW, pool).await.unwrap();

    let (fetch, job, live_plan): (i64, i64, i64) = sqlx::query_as(
        "WITH job AS (
             INSERT INTO build_jobs (repository_id, arch, package_name, repo_shard_id, job_name,
                                     srcmd5, versrel, bcnt, epoch, kind, task_spec, max_attempts,
                                     state, attempt, lease_id, lease_expires_at, session_id)
             SELECT p.repository_id, p.arch, '_yocto_prepare:fetch:legacy', j.repo_shard_id,
                    'legacy-fetch', c.digest, '', 0, j.epoch, 'yocto_prepare', c.inputs, 3,
                    'dispatched', 2, nextval('build_job_lease_seq'), now() + interval '1 hour', 'worker'
             FROM yocto_preparations p JOIN build_jobs j ON j.id = p.job_id
             JOIN yocto_contexts c ON c.id = p.context_id
             WHERE p.kind = 'plan' AND p.state IS NULL
             RETURNING id, repository_id, arch
         ), fetch_receipt AS (
             INSERT INTO yocto_preparations (kind, context_id, repository_id, arch, job_id)
             SELECT 'fetch', c.id, j.repository_id, j.arch, j.id
             FROM job j JOIN yocto_contexts c USING (repository_id, arch)
             RETURNING id, job_id, repository_id, arch
         )
         SELECT f.id, f.job_id, t.current_plan_id
         FROM fetch_receipt f JOIN yocto_targets t USING (repository_id, arch)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let before = linked_provenance(pool).await;

    MIGRATOR.run_to(PREPARE_BASELINE, pool).await.unwrap();

    assert_eq!(
        task_state(pool, fetch).await,
        ("cancelled".into(), Some(job)),
    );
    let (attempt, baseline, output, still_current, released): (i32, Option<i64>, Value, i64, bool) =
        sqlx::query_as(
            "SELECT q.attempt, q.baseline_plan_id, q.output, t.current_plan_id,
                    j.state = 'cancelled' AND j.lease_id IS NULL AND j.session_id IS NULL
             FROM yocto_preparations q JOIN build_jobs j ON j.id = q.job_id
             JOIN yocto_targets t ON (t.repository_id, t.arch) = (q.repository_id, q.arch)
             WHERE q.id = $1",
        )
        .bind(fetch)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(attempt, 2);
    assert!(baseline.is_none());
    assert_eq!(output["code"], "baseline_unbound");
    assert_eq!(still_current, live_plan);
    assert!(released);
    assert_eq!(linked_provenance(pool).await, before);
    fixture.close().await;
}

async fn task_state(pool: &PgPool, id: i64) -> (String, Option<i64>) {
    sqlx::query_as("SELECT state, job_id FROM yocto_preparation_state WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read migrated preparation state")
}

async fn linked_provenance(pool: &PgPool) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
            'plan', (SELECT to_jsonb(p) FROM yocto_plans p),
            'target', (SELECT to_jsonb(t) FROM yocto_targets t WHERE current_plan_id IS NOT NULL),
            'result', (SELECT to_jsonb(r) FROM yocto_unit_results r),
            'download', (SELECT to_jsonb(d) FROM yocto_downloads d),
            'cursor', (SELECT to_jsonb(c) FROM yocto_planning_cursors c),
            'pr', (SELECT jsonb_agg(to_jsonb(p) ORDER BY value) FROM yocto_pr_values p)
         )",
    )
    .fetch_one(pool)
    .await
    .expect("read linked Yocto provenance")
}

async fn seed_legacy_schema(pool: &PgPool) {
    sqlx::raw_sql(
        "INSERT INTO storage_shards (kind, name, internal_url, external_url, is_default)
         VALUES ('src', 'src', 'https://src.invalid', 'https://src.invalid', true),
                ('repo', 'default', 'https://repo.invalid', 'https://repo.invalid', true),
                ('repo', 'preferred', 'https://preferred.invalid', 'https://preferred.invalid', false);
         INSERT INTO projects (name, src_shard_id, repo_shard_id)
         SELECT name, (SELECT id FROM storage_shards WHERE kind = 'src'),
                (SELECT id FROM storage_shards WHERE name = 'preferred')
         FROM (VALUES ('Composition'), ('Deleted')) AS fixture(name);
         INSERT INTO yocto_domains (name) VALUES ('domain');
         INSERT INTO yocto_projects (project_id, role, domain_id)
         SELECT p.id, 'composition', d.id FROM projects p CROSS JOIN yocto_domains d
         WHERE p.name IN ('Composition', 'Deleted') AND d.name = 'domain';
         INSERT INTO repositories (project_id, name)
         SELECT project_id, 'machine' FROM yocto_projects;
         INSERT INTO repository_architectures (repository_id, arch, position)
         SELECT r.id, a.arch, a.position FROM repositories r
         CROSS JOIN (VALUES ('x86_64', 0), ('aarch64', 1), ('i586', 2)) AS a(arch, position);
         INSERT INTO yocto_targets (repository_id, arch, requested_generation, settle_seq)
         SELECT repository_id, arch, 2, 3 FROM repository_architectures;
         INSERT INTO yocto_contexts (repository_id, arch, digest, inputs)
         SELECT t.repository_id, t.arch, repeat('a', 64),
                jsonb_build_object('executor_image', 'executor:fixed', 'domain_id', d.id,
                                   'release', 'release', 'layers', jsonb_build_array())
         FROM yocto_targets t CROSS JOIN yocto_domains d WHERE d.name = 'domain';
         INSERT INTO leader_epochs (name, epoch, holder, acquired_at)
         VALUES ('scheduler:x86_64', 17, 'scheduler', now()),
                ('dispatcher:reaper', 42, 'dispatcher', now());
         SELECT setval('yocto_task_lease_seq', 71);

         INSERT INTO yocto_tasks
             (context_id, repository_id, arch, kind, state, max_attempts, attempt, lease_id,
              lease_expires_at, generation, settled_at, output, created_at, updated_at)
         SELECT c.id, c.repository_id, c.arch, f.kind, f.state, 3, f.attempt, f.lease_id,
                CASE WHEN f.lease_id IS NOT NULL THEN now() + interval '1 hour' END,
                f.generation, CASE WHEN f.kind = 'plan' THEN 3 END, f.output,
                '2026-12-31 10:00:00+00', '2026-12-31 11:00:00+00'
         FROM (VALUES
             (1, 'Composition', 'x86_64', 'plan', 'succeeded', 1, NULL::bigint, 1,
                jsonb_build_object('blob_sha256', repeat('b', 64), 'stats', '{}'::jsonb)),
             (2, 'Composition', 'x86_64', 'fetch', 'failed', 3, NULL, NULL, '{\"code\":\"fetch\"}'),
             (3, 'Composition', 'x86_64', 'resolve', 'running', 3, 71, NULL, NULL),
             (4, 'Composition', 'x86_64', 'resolve', 'pending', 1, NULL, NULL, NULL),
             (5, 'Composition', 'x86_64', 'plan', 'pending', 0, NULL, 2, NULL),
             (6, 'Composition', 'aarch64', 'fetch', 'pending', 0, NULL, NULL, NULL),
             (7, 'Composition', 'i586', 'fetch', 'pending', 1, NULL, NULL, NULL),
             (8, 'Deleted', 'x86_64', 'resolve', 'pending', 1, NULL, NULL, NULL)
         ) AS f(ord, project, arch, kind, state, attempt, lease_id, generation, output)
         JOIN projects p ON p.name = f.project
         JOIN repositories r ON r.project_id = p.id
         JOIN yocto_contexts c ON c.repository_id = r.id AND c.arch = f.arch
         ORDER BY f.ord;

         INSERT INTO yocto_plans
             (context_id, repository_id, arch, epoch, generation, settled_at, task_id, blob_sha256)
         SELECT context_id, repository_id, arch, 17, generation, settled_at, id, output->>'blob_sha256'
         FROM yocto_tasks WHERE state = 'succeeded';
         UPDATE yocto_targets t SET current_plan_id = p.id FROM yocto_plans p
         WHERE (t.repository_id, t.arch) = (p.repository_id, p.arch);
         INSERT INTO yocto_unit_results
             (repository_id, arch, unit, plan_id, job_id, job_attempt, expected_signature, status)
         SELECT repository_id, arch, 'demo', id, 101, 2, repeat('c', 64), 'succeeded'
         FROM yocto_plans;
         INSERT INTO yocto_downloads
             (task_id, domain_id, filename, sha256, size, source_host, source_port, private)
         SELECT t.id, d.id, 'archive.tar', repeat('d', 64), 2048, 'source.invalid', 443, true
         FROM yocto_tasks t CROSS JOIN yocto_domains d WHERE t.state = 'running' AND d.name = 'domain';
         INSERT INTO yocto_planning_cursors
             (repository_id, arch, version, desired_context_id, desired_resolve, input_round,
              resolve_task_id, resolve_context_id, resolve_round, resolve_consumed)
         SELECT repository_id, arch, 4, context_id, true, 2, id, context_id, 2, false
         FROM yocto_tasks WHERE state = 'running';
         INSERT INTO yocto_pr_values (domain_id, version, pkgarch, checksum, value)
         SELECT id, 'v1', 'test', 'checksum', value
         FROM yocto_domains CROSS JOIN (VALUES (1), (3)) AS history(value) WHERE name = 'domain';
         DELETE FROM repository_architectures WHERE arch = 'i586';
         UPDATE projects SET deleted_at = now() WHERE name = 'Deleted';",
    )
    .execute(pool)
    .await
    .expect("populate the pre-upgrade queue, plan, cache and cursor");
}
