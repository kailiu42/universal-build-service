use std::num::NonZeroU32;

use ubs_db::build::jobs::{
    BuildJobRepository, MatchCursor, NewBuildJob, PgBuildJobs, PricedCandidate,
};
use ubs_db::build::{BuildError, policies};
use ubs_model::types::{
    ExecutionClass, GrantRecord, ResourceGrant, ResourcePolicy, ResourceVector,
};

use super::build_dispatch_claims::assert_unassigned;
use super::{DEADLINE, Fixture, JOB_META_MD5, LEASE, SRCMD5, selector};

#[tokio::test]
async fn priced_candidate_contains_the_scheduled_recipe_metadata() {
    let fixture = Fixture::start().await;
    let package = "pkg:flavor".parse().expect("valid package name");
    let srcmd5 = SRCMD5.parse().expect("valid source checksum");
    let meta_md5 = JOB_META_MD5.parse().expect("valid job meta checksum");
    let mut tx = fixture.begin().await;
    let id = PgBuildJobs
        .create(
            &mut tx,
            &fixture.epoch,
            NewBuildJob {
                versrel: "3.5-9",
                recipe_type: Some("spec"),
                recipe_max_jobs: NonZeroU32::new(7),
                ..fixture.new_job(&package, &srcmd5, &meta_md5)
            },
        )
        .await
        .expect("schedule a job with pricing metadata");
    tx.commit().await.expect("commit scheduled job");

    inspect_candidates(&fixture, |page| {
        let [candidate] = page else {
            panic!("expected one candidate, got {page:?}");
        };
        assert_eq!(candidate.id, id);
        assert_eq!(candidate.package_name, package);
        assert_eq!(candidate.versrel, "3.5-9");
        assert_eq!(candidate.recipe_type.as_deref(), Some("spec"));
        assert_eq!(candidate.recipe_max_jobs, Some(7));
    })
    .await;
    fixture.close().await;
}

#[tokio::test]
async fn corrupt_resource_policy_aborts_pricing_without_assigning_the_job() {
    let fixture = Fixture::start().await;
    let id = fixture.schedule("corrupt-policy", false).await;
    let pool = fixture.test.db().pool();
    sqlx::query(
        "ALTER TABLE resource_policies DROP CONSTRAINT resource_policies_execution_provider_check",
    )
    .execute(pool)
    .await
    .expect("allow corruption in this isolated database");
    sqlx::query(
        "WITH editor AS (INSERT INTO users (login) VALUES ('editor') RETURNING id)
         INSERT INTO resource_policies (project_id, execution_provider, updated_by)
         SELECT repository.project_id, 'invalid', editor.id
         FROM repositories repository CROSS JOIN editor WHERE repository.id = $1",
    )
    .bind(fixture.target.repository_id)
    .execute(pool)
    .await
    .expect("seed an invalid project execution provider policy");

    let result = fixture
        .queue
        .claim_priced(
            &selector("corrupt-policy"),
            LEASE,
            "worker",
            &mut MatchCursor::default(),
            |_| panic!("corrupt policy cannot be ignored or replaced by a default"),
        )
        .await;
    assert!(
        matches!(result, Err(BuildError::InvalidInput)),
        "{result:?}"
    );
    let persisted: (String, i32, Option<i64>) =
        sqlx::query_as("SELECT state, attempt, lease_id FROM build_jobs WHERE id = $1")
            .bind(id.get())
            .fetch_one(pool)
            .await
            .expect("read the job after failed pricing");
    assert_eq!(persisted, ("scheduled".into(), 0, None));
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn final_claim_skips_busy_project_and_rejects_policy_committed_during_pricing() {
    let fixture = Fixture::start().await;
    let job = fixture.schedule("policy-race", false).await;
    let mut edit = fixture
        .test
        .db()
        .pool()
        .begin()
        .await
        .expect("begin policy edit");
    let editor = sqlx::query_scalar("INSERT INTO users (login) VALUES ('editor') RETURNING id")
        .fetch_one(&mut *edit)
        .await
        .expect("create the policy editor");
    let project = sqlx::query_scalar("SELECT project_id FROM repositories WHERE id = $1")
        .bind(fixture.target.repository_id)
        .fetch_one(&mut *edit)
        .await
        .expect("resolve the build project's id");
    policies::write(
        &mut edit,
        project,
        None,
        &ResourcePolicy {
            worker_pool: Some("restricted".into()),
            ..ResourcePolicy::default()
        },
        editor,
    )
    .await
    .expect("stage the first project policy override");

    let session = selector("policy-race");
    let claim = tokio::time::timeout(
        DEADLINE,
        fixture.queue.claim_priced(
            &session,
            LEASE,
            "worker",
            &mut MatchCursor::default(),
            |candidates| {
                assert_eq!(candidates[0].policy.worker_pool, None);
                Some((job, grant()))
            },
        ),
    )
    .await
    .expect("claim must not wait for the project while holding the job row")
    .expect("skip the locked project");
    assert!(claim.is_none());

    let (priced, observed) = tokio::sync::oneshot::channel();
    let (committed, published) = std::sync::mpsc::channel();
    let writer = tokio::spawn(async move {
        tokio::time::timeout(DEADLINE, observed)
            .await
            .expect("pricing sees the previous policy before the edit commits")
            .expect("the candidate was priced");
        edit.commit().await.expect("commit the policy edit");
        committed.send(()).unwrap();
    });
    let mut priced = Some(priced);
    let claim = fixture
        .queue
        .claim_priced(
            &session,
            LEASE,
            "worker",
            &mut MatchCursor::default(),
            move |candidates| {
                assert_eq!(candidates[0].policy.worker_pool, None);
                priced.take().unwrap().send(()).unwrap();
                tokio::task::block_in_place(|| published.recv_timeout(DEADLINE))
                    .expect("publish the edit before final claim");
                Some((job, grant()))
            },
        )
        .await
        .expect("discard the stale grant");
    writer.await.expect("join the policy writer");
    assert!(claim.is_none());
    assert_unassigned(&fixture, &[job.get()]).await;

    inspect_candidates(&fixture, |candidates| {
        assert_eq!(
            candidates[0].policy.worker_pool.as_deref(),
            Some("restricted")
        );
    })
    .await;
    fixture.close().await;
}

async fn inspect_candidates(fixture: &Fixture, mut inspect: impl FnMut(&[PricedCandidate]) + Send) {
    let mut visited = false;
    let claim = fixture
        .queue
        .claim_priced(
            &selector("inspect-pricing"),
            LEASE,
            "worker",
            &mut MatchCursor::default(),
            |page| {
                visited = true;
                inspect(page);
                None
            },
        )
        .await
        .expect("read candidate page for pricing");
    assert!(visited, "a scheduled job must reach the price callback");
    assert!(claim.is_none(), "inspection must not claim any jobs");
}

fn grant() -> GrantRecord {
    GrantRecord {
        attempt: 0,
        pool: "default".into(),

        actual: ResourceGrant {
            charged: ResourceVector {
                cpu_millis: 1_000,
                memory_bytes: 1 << 30,
                disk_bytes: 1 << 30,
            },
            jobs: 1,
            cpu_limit_millis: 1_000,
        },

        recipe_type: "spec".into(),
        execution_class: ExecutionClass::Kvm,
    }
}
