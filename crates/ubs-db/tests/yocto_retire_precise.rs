#![cfg(feature = "testing")]

use std::{collections::BTreeSet, time::Duration};

use serde_json::Value;
use sqlx::{PgPool, migrate::Migrator, postgres::PgListener};
use ubs_db::{
    build::{
        BuildError, Target,
        jobs::{BuildJobRepository, JobLease, PgBuildJobs},
    },
    testing::TestDb,
    yocto::results::import_committed,
};

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
const PREVIOUS: i64 = 20270101000005;
const RETIRE_PRECISE: i64 = 20270101000006;

#[tokio::test]
async fn populated_upgrade_retires_precise_jobs_without_rewriting_history() {
    let fixture = TestDb::empty().await;
    let pool = fixture.db().pool();
    MIGRATOR.run_to(PREVIOUS, pool).await.unwrap();
    seed(pool).await;
    let before = retained_data(pool).await;
    let mut listener = PgListener::connect_with(pool).await.unwrap();
    listener.listen("ubs_dispatch").await.unwrap();

    let (repository_id, shard, live, live_lease, finished, finished_lease): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT j.repository_id, j.repo_shard_id, j.id, j.lease_id, f.id, f.committed_lease_id
         FROM build_jobs j JOIN build_jobs f USING (repository_id, arch)
         WHERE j.job_name = 'building' AND f.job_name = 'finished'",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    MIGRATOR.run_to(RETIRE_PRECISE, pool).await.unwrap();
    let notified = tokio::time::timeout(Duration::from_secs(5), async {
        let mut notified = BTreeSet::new();
        for _ in 0..5 {
            notified.insert(listener.recv().await.unwrap().payload().to_owned());
        }
        notified
    })
    .await
    .expect("wake each target after retirement, including already terminal work");
    assert_eq!(notified.len(), 5);
    assert!(notified.contains(&format!("yocto:x86_64:{repository_id}")));
    assert!(notified.contains(&format!("yocto:aarch64:{repository_id}")));
    drop(listener);

    type SettledJob = (String, String, i32, Option<i64>, Option<Value>, bool);
    let jobs: Vec<SettledJob> = sqlx::query_as(
        "SELECT j.job_name, j.state, s.attempt, s.lease_id, s.submission,
                j.lease_id IS NULL AND j.lease_expires_at IS NULL AND j.session_id IS NULL
                AND j.worker_id IS NULL AND j.host_arch IS NULL AND j.cancel_mode IS NULL
                AND j.result IS NULL
         FROM build_jobs j JOIN yocto_job_settlements s ON s.job_id = j.id
         WHERE j.job_name <> 'settled' ORDER BY j.job_name",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        jobs.iter()
            .map(|(name, state, attempt, lease, submission, released)| {
                (
                    name.as_str(),
                    state.as_str(),
                    *attempt,
                    *lease,
                    submission.is_none() && *released,
                )
            })
            .collect::<Vec<_>>(),
        [
            ("building", "cancelled", 2, None, true),
            ("deleted", "cancelled", 0, None, true),
            ("discard", "cancelled", 1, None, true),
            ("exhausted", "cancelled", 5, None, true),
            ("failed", "failed", 1, None, true),
            ("finished", "cancelled", 1, None, true),
            ("legacy", "cancelled", 1, None, true),
            ("scheduled", "cancelled", 0, None, true),
            ("stale", "cancelled", 0, None, true),
        ]
    );
    let resources: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM dispatch_reservations),
                (SELECT count(*) FROM yocto_feed_cache_owners)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(resources, (0, 0));

    let watermarks: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT p.name, t.arch, t.requested_generation, t.settle_seq
         FROM yocto_targets t JOIN repositories r ON r.id = t.repository_id
         JOIN projects p ON p.id = r.project_id ORDER BY p.name, t.arch",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        watermarks
            .iter()
            .map(|(name, arch, generation, seq)| (name.as_str(), arch.as_str(), *generation, *seq))
            .collect::<Vec<_>>(),
        [
            ("Cancelled", "x86_64", 1, 9),
            ("Deleted", "x86_64", 1, 8),
            ("Mixed", "aarch64", 2, 8),
            ("Mixed", "x86_64", 6, 11),
            ("Stale", "x86_64", 2, 8),
        ]
    );
    let waves: Vec<(String, String, i64, i64, bool)> = sqlx::query_as(
        "SELECT p.name, w.arch, w.generation, w.wave_settled_job_count, w.wave_completed_at IS NOT NULL
         FROM yocto_plans w JOIN repositories r ON r.id = w.repository_id
         JOIN projects p ON p.id = r.project_id ORDER BY p.name, w.arch, w.generation",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        waves
            .iter()
            .map(|(name, arch, generation, count, done)| {
                (name.as_str(), arch.as_str(), *generation, *count, *done)
            })
            .collect::<Vec<_>>(),
        [
            ("Cancelled", "x86_64", 1, 2, true),
            ("Deleted", "x86_64", 1, 1, true),
            ("Mixed", "aarch64", 1, 1, true),
            ("Mixed", "x86_64", 4, 5, true),
            ("Stale", "x86_64", 1, 1, true),
            ("Stale", "x86_64", 2, 0, false),
        ]
    );
    let requests: Vec<(String, i64, bool)> = sqlx::query_as(
        "SELECT unit, generation, requested_at = '2026-12-31 10:00:00+00'
         FROM yocto_rebuild_requests ORDER BY unit",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        requests,
        [("newer".into(), 6, true), ("restore".into(), 6, false)]
    );
    assert_eq!(retained_data(pool).await, before);

    let stale = JobLease::from_wire(
        u64::try_from(live).unwrap(),
        2,
        u64::try_from(live_lease).unwrap(),
    )
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(matches!(
        PgBuildJobs
            .renew(&mut tx, stale, Duration::from_secs(60))
            .await,
        Err(BuildError::Fenced)
    ));
    tx.rollback().await.unwrap();
    let staged = JobLease::from_wire(
        u64::try_from(finished).unwrap(),
        1,
        u64::try_from(finished_lease).unwrap(),
    )
    .unwrap();
    let target = Target {
        repository_id,
        arch: "x86_64".try_into().unwrap(),
    };
    let mut tx = pool.begin().await.unwrap();
    assert!(
        !import_committed(&mut tx, shard, &target, staged.job, staged.lease_id)
            .await
            .expect("volume recovery may discard this aborted staging journal")
    );
    tx.rollback().await.unwrap();
    assert!(
        PgBuildJobs
            .finished_yocto_imports(&mut pool.acquire().await.unwrap(), shard, None, 64)
            .await
            .unwrap()
            .is_empty()
    );

    check_guard(pool).await;
    fixture.close().await;
}

async fn check_guard(pool: &PgPool) {
    const INSERT: &str = "INSERT INTO build_jobs
         (repository_id, arch, package_name, repo_shard_id, job_name, srcmd5, versrel,
          bcnt, epoch, kind, task_spec, state)
         SELECT repository_id, arch, '_yocto_build:23', repo_shard_id, 'guard', srcmd5, '',
                0, epoch, kind, $1, $2 FROM build_jobs WHERE job_name = 'batch'";
    for spec in [
        serde_json::json!({"mode": "precise"}),
        serde_json::json!({}),
    ] {
        let err = sqlx::query(INSERT)
            .bind(spec)
            .bind("scheduled")
            .execute(pool)
            .await
            .expect_err("reject a new executable Precise job");
        assert_eq!(
            err.as_database_error().and_then(|err| err.constraint()),
            Some("build_jobs_yocto_precise_retired")
        );
    }
    let err = sqlx::query(
        "UPDATE build_jobs SET task_spec = task_spec || '{\"mode\":\"precise\"}'
         WHERE job_name = 'batch'",
    )
    .execute(pool)
    .await
    .expect_err("reject changing an active Batch payload into Precise");
    assert_eq!(
        err.as_database_error().and_then(|err| err.constraint()),
        Some("build_jobs_yocto_precise_retired")
    );
    sqlx::query(INSERT)
        .bind(serde_json::json!({"mode": "precise"}))
        .bind("cancelled")
        .execute(pool)
        .await
        .expect("terminal historical Precise records are allowed");
    sqlx::query("DELETE FROM build_jobs WHERE job_name = 'guard'")
        .execute(pool)
        .await
        .expect("allow retention to remove a terminal fixture");
    sqlx::query(INSERT)
        .bind(serde_json::json!({"mode": "batch"}))
        .bind("scheduled")
        .execute(pool)
        .await
        .expect("an explicit Batch spec wins over a historical slot convention");
}

async fn retained_data(pool: &PgPool) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'plans', (SELECT jsonb_agg(to_jsonb(p) - 'wave_settled_job_count' - 'wave_completed_at'
                                        ORDER BY id) FROM yocto_plans p),
             'targets', (SELECT jsonb_agg(to_jsonb(t) - 'requested_generation' - 'settle_seq'
                                          ORDER BY repository_id, arch) FROM yocto_targets t),
             'jobs', (SELECT jsonb_agg(to_jsonb(j) ORDER BY id) FROM build_jobs j
                      WHERE job_name IN ('settled', 'batch', 'failed')),
             'settled', (SELECT to_jsonb(s) FROM yocto_job_settlements s
                         JOIN build_jobs j ON j.id = s.job_id WHERE j.job_name = 'settled'),
             'commits', (SELECT to_jsonb(c) FROM yocto_import_commits c),
             'history', (SELECT to_jsonb(h) FROM yocto_unit_history h),
             'results', (SELECT to_jsonb(u) FROM yocto_unit_results u),
             'publication', (SELECT to_jsonb(r) FROM yocto_plan_publication_refs r),
             'pr', (SELECT to_jsonb(v) FROM yocto_pr_values v)
         )",
    )
    .fetch_one(pool)
    .await
    .expect("read retained history and publication data")
}

async fn seed(pool: &PgPool) {
    sqlx::raw_sql(
        r#"
        INSERT INTO storage_shards (kind, name, internal_url, external_url)
        VALUES ('src', 'src', 'https://src.test', 'https://src.test'),
               ('repo', 'repo', 'https://repo.test', 'https://repo.test');
        INSERT INTO projects (name, src_shard_id, repo_shard_id)
        SELECT name, (SELECT id FROM storage_shards WHERE kind = 'src'),
                     (SELECT id FROM storage_shards WHERE kind = 'repo')
        FROM (VALUES ('Mixed'), ('Stale'), ('Deleted'), ('Cancelled')) AS fixture(name);
        INSERT INTO yocto_domains (name) VALUES ('domain');
        INSERT INTO yocto_projects (project_id, role, domain_id)
        SELECT p.id, 'composition', d.id FROM projects p CROSS JOIN yocto_domains d;
        INSERT INTO repositories (project_id, name) SELECT id, 'machine' FROM projects;
        INSERT INTO repository_architectures (repository_id, arch, position)
        SELECT r.id, arch, position FROM repositories r JOIN projects p ON p.id = r.project_id
        CROSS JOIN (VALUES ('x86_64', 0), ('aarch64', 1)) AS a(arch, position)
        WHERE arch = 'x86_64' OR p.name = 'Mixed';
        INSERT INTO yocto_targets
            (repository_id, arch, requested_generation, settle_seq, rebuild_generation,
             dispatch_rebuild_generation, dispatch_precise_waves)
        SELECT r.id, a.arch, CASE WHEN p.name = 'Mixed' AND a.arch = 'x86_64' THEN 6
                                  WHEN p.name = 'Stale' THEN 2 ELSE 1 END,
               7, 1, 1, 2
        FROM repository_architectures a JOIN repositories r ON r.id = a.repository_id
        JOIN projects p ON p.id = r.project_id;
        INSERT INTO yocto_contexts (repository_id, arch, digest, inputs)
        SELECT t.repository_id, t.arch, repeat(c.hex, 64), '{}'
        FROM yocto_targets t JOIN repositories r ON r.id = t.repository_id
        JOIN projects p ON p.id = r.project_id CROSS JOIN (VALUES ('a'), ('b')) AS c(hex)
        WHERE c.hex = 'a' OR p.name = 'Stale';
        INSERT INTO yocto_preparations
            (kind, state, context_id, repository_id, arch, attempt, generation, settled_at)
        SELECT 'plan', 'succeeded', c.id, c.repository_id, c.arch, 1,
               CASE WHEN p.name = 'Mixed' AND c.arch = 'x86_64' THEN 4
                    WHEN c.digest = repeat('b', 64) THEN 2 ELSE 1 END,
               6
        FROM yocto_contexts c JOIN repositories r ON r.id = c.repository_id
        JOIN projects p ON p.id = r.project_id;
        INSERT INTO yocto_plans
            (context_id, repository_id, arch, epoch, generation, settled_at, task_id, blob_sha256,
             dispatched, dispatched_job_count, wave_mode, wave_enqueued_at, wave_settled_job_count)
        SELECT q.context_id, q.repository_id, q.arch, 1, q.generation, q.settled_at, q.id,
               repeat('c', 64), true, CASE WHEN q.generation = 4 THEN 5
                                           WHEN p.name = 'Cancelled' THEN 2 ELSE 1 END,
               CASE WHEN q.generation = 2 THEN 'batch' ELSE 'precise' END,
               '2026-12-31 09:00:00+00', CASE WHEN q.generation = 4 THEN 1 ELSE 0 END
        FROM yocto_preparations q JOIN repositories r ON r.id = q.repository_id
        JOIN projects p ON p.id = r.project_id;
        UPDATE yocto_targets t SET current_plan_id = p.id FROM yocto_plans p
        WHERE (p.repository_id, p.arch) = (t.repository_id, t.arch)
          AND p.generation = (SELECT max(w.generation) FROM yocto_plans w
                              WHERE (w.repository_id, w.arch) = (t.repository_id, t.arch));

        WITH inserted AS (
            INSERT INTO build_jobs
                (repository_id, arch, package_name, repo_shard_id, job_name, srcmd5, versrel,
                 bcnt, epoch, kind, task_spec, state, attempt, lease_id, lease_expires_at,
                 worker_id, host_arch, session_id, committed_lease_id, committed_at,
                 manifest, manifest_digest, result, finished_at)
            SELECT w.repository_id, w.arch, '_yocto_build:' || f.slot, p.repo_shard_id, f.name,
                   w.blob_sha256, '', 0, 1, 'yocto_build',
                   jsonb_strip_nulls(jsonb_build_object('version', 1, 'plan_id', w.id,
                     'mode', f.mode, 'ignore_sstate', CASE WHEN f.forced THEN jsonb_build_array(f.pn) END)),
                   f.state, f.attempt, CASE WHEN f.state IN ('building', 'dispatched')
                                           THEN nextval('build_job_lease_seq') END,
                   CASE WHEN f.state IN ('building', 'dispatched') THEN now() + interval '1 hour' END,
                   CASE WHEN f.state = 'building' THEN 'worker' END,
                   CASE WHEN f.state = 'building' THEN w.arch END,
                   CASE WHEN f.state IN ('building', 'dispatched') THEN 'session' END,
                   CASE WHEN f.committed THEN nextval('build_job_lease_seq') END,
                   CASE WHEN f.committed THEN now() END,
                   CASE WHEN f.committed THEN '[]'::jsonb END,
                   CASE WHEN f.committed THEN decode(repeat('00', 32), 'hex') END,
                   CASE WHEN f.committed THEN 'succeeded' END,
                   CASE WHEN f.committed OR f.state = 'failed' THEN now() END
            FROM (VALUES
                ('Mixed', 'x86_64', 4, 1, 'scheduled', 'scheduled', 0, 'precise', 'restore-recipe', true, false),
                ('Mixed', 'x86_64', 4, 2, 'building', 'building', 2, 'precise', 'newer-recipe', true, false),
                ('Mixed', 'x86_64', 4, 3, 'finished', 'finished', 1, 'precise', 'finished', false, true),
                ('Mixed', 'x86_64', 4, 4, 'failed', 'failed', 1, 'precise', 'failed', true, false),
                ('Mixed', 'x86_64', 4, 5, 'settled', 'done', 1, 'precise', 'settled', true, true),
                ('Mixed', 'aarch64', 1, 1, 'legacy', 'dispatched', 1, NULL, 'legacy', false, false),
                ('Stale', 'x86_64', 1, 1, 'stale', 'scheduled', 0, 'precise', 'stale', true, false),
                ('Stale', 'x86_64', 2, 2, 'batch', 'scheduled', 0, 'batch', 'stale', false, false),
                ('Deleted', 'x86_64', 1, 1, 'deleted', 'scheduled', 0, 'precise', 'deleted', true, false),
                ('Cancelled', 'x86_64', 1, 1, 'discard', 'dispatched', 1, 'precise', 'discard', true, false),
                ('Cancelled', 'x86_64', 1, 2, 'exhausted', 'scheduled', 5, 'precise', 'exhausted', true, false)
            ) AS f(project, arch, generation, slot, name, state, attempt, mode, pn, forced, committed)
            JOIN projects p ON p.name = f.project JOIN repositories r ON r.project_id = p.id
            JOIN yocto_plans w ON (w.repository_id, w.arch, w.generation) = (r.id, f.arch, f.generation)
            RETURNING id, job_name, task_spec
        ), units AS (
            INSERT INTO yocto_plan_units (plan_id, unit, pn, layer, recipe_path, appends, signature)
            SELECT (task_spec ->> 'plan_id')::bigint,
                   CASE job_name WHEN 'scheduled' THEN 'restore' WHEN 'building' THEN 'newer'
                                 WHEN 'batch' THEN 'stale' ELSE job_name END,
                   COALESCE(task_spec #>> '{ignore_sstate,0}',
                            CASE job_name WHEN 'batch' THEN 'stale' ELSE job_name END),
                   'meta', 'recipes/demo.bb', '[]', repeat('d', 64)
            FROM inserted RETURNING plan_id, unit, signature
        )
        INSERT INTO yocto_job_units (job_id, plan_id, unit, expected_signature)
        SELECT j.id, u.plan_id, u.unit, u.signature FROM inserted j JOIN units u
            ON u.plan_id = (j.task_spec ->> 'plan_id')::bigint
            AND u.unit = CASE j.job_name WHEN 'scheduled' THEN 'restore' WHEN 'building' THEN 'newer'
                                         WHEN 'batch' THEN 'stale' ELSE j.job_name END;
        UPDATE build_jobs SET cancel_mode = 'discard', cancel_requested_at = now()
        WHERE job_name = 'discard';

        INSERT INTO yocto_job_settlements (job_id, attempt, lease_id, submission)
        SELECT id, attempt, committed_lease_id, '{}' FROM build_jobs WHERE job_name = 'settled';
        INSERT INTO yocto_import_commits (job_id, attempt, lease_id, repo_shard_id, repository_id, arch)
        SELECT id, attempt, committed_lease_id, repo_shard_id, repository_id, arch
        FROM build_jobs WHERE job_name = 'settled';
        INSERT INTO yocto_unit_history
            (repository_id, arch, job_id, attempt, unit, plan_id, expected_signature, actual_signature, status)
        SELECT j.repository_id, j.arch, j.id, j.attempt, u.unit, u.plan_id,
               u.expected_signature, u.expected_signature, 'succeeded'
        FROM build_jobs j JOIN yocto_job_units u ON u.job_id = j.id WHERE j.job_name = 'settled';
        INSERT INTO yocto_unit_results
            (repository_id, arch, job_id, job_attempt, unit, plan_id, expected_signature,
             actual_signature, status, last_success_signature)
        SELECT repository_id, arch, job_id, attempt, unit, plan_id, expected_signature,
               actual_signature, status, actual_signature FROM yocto_unit_history;
        INSERT INTO yocto_plan_publication_refs (plan_id, repository_id, arch, snapshot)
        SELECT plan_id, repository_id, arch, 'published' FROM yocto_unit_history;
        INSERT INTO yocto_pr_values (domain_id, version, pkgarch, checksum, value)
        SELECT id, 'v1', 'x86_64', 'checksum', 3 FROM yocto_domains;
        INSERT INTO yocto_rebuild_requests (repository_id, arch, unit, generation, requested_at)
        SELECT repository_id, arch, 'newer', 6, '2026-12-31 10:00:00+00'
        FROM build_jobs WHERE job_name = 'building';
        INSERT INTO workers (worker_id, auth_subject, pool, host_arch, build_arches,
                             sandbox, host_labels, worker_version, protocol_revision, slots)
        VALUES ('worker', 'worker', 'pool', 'x86_64', '{x86_64}', 'sandbox', '{}', '1', 1, 1);
        INSERT INTO dispatch_reservations (worker_id, job_id, pool, arch, reserved, starts_at, expires_at)
        SELECT worker_id, id, 'pool', arch, '{}', now(), now() + interval '1 hour'
        FROM build_jobs WHERE job_name = 'building';
        INSERT INTO yocto_feed_cache_owners (domain_id, job_id, attempt, lease_id)
        SELECT d.id, j.id, j.attempt, j.lease_id FROM build_jobs j CROSS JOIN yocto_domains d
        WHERE j.job_name = 'building';
        UPDATE projects SET deleted_at = now() WHERE name = 'Deleted';
        "#,
    )
    .execute(pool)
    .await
    .expect("populate pre-retirement Precise and Batch jobs");
}
