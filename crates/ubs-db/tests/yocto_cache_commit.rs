#![cfg(feature = "testing")]

use sqlx::{PgPool, PgTransaction};
use ubs_db::build::jobs::JobLease;
use ubs_db::testing::{TestDb, expire_build_job_lease};
use ubs_db::yocto::cache_commit::{
    BuildCacheDelta, BuildCacheMode, CacheCommitError, CacheCommitStatus, HashChange, PrChange,
    PrRevision, begin_build_cache, commit_build_cache, read_build_pr,
};
use ubs_db::yocto::{hashequiv, pr};

const METHOD: &str = "oe.hash";
const ARCH: &str = "x86_64";
const VERSION: &str = "recipe-1.0";

#[tokio::test]
async fn feed_commit_preserves_hash_bindings_and_pr_history_and_replays_once() {
    let f = Fixture::new().await;
    let lease = f.job("first", f.domain, true).await;
    let mut seed = f.begin().await;
    hashequiv::report(
        &mut seed,
        f.domain,
        hashequiv::OutputReport {
            method: METHOD,
            taskhash: "first-task",
            outhash: "first-output",
            unihash: "canonical",
            source: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        pr::get_pr(&mut seed, f.domain, VERSION, ARCH, "original")
            .await
            .unwrap(),
        0
    );
    seed.commit().await.unwrap();

    let mut read = f.begin().await;
    assert_eq!(
        read_build_pr(&mut read, lease, f.domain, VERSION, ARCH)
            .await
            .unwrap(),
        Some(("original".into(), 0))
    );
    read.commit().await.unwrap();

    let hashes = [
        HashChange::Output {
            method: METHOD,
            taskhash: "new-task",
            outhash: "first-output",
            unihash: "proposal",
            source: None,
        },
        equiv("first-task", "replacement"),
    ];
    let changes = [
        step(
            VERSION,
            Some(revision("original", 0)),
            Some(revision("new", 1)),
        ),
        step(
            VERSION,
            Some(revision("new", 1)),
            Some(revision("original", 2)),
        ),
        step(VERSION, Some(revision("original", 2)), None),
    ];
    let delta = BuildCacheDelta {
        hashes: &hashes,
        pr: &changes,
    };
    let (first, second) = tokio::join!(
        f.commit(lease, BuildCacheMode::Feed, delta),
        f.commit(lease, BuildCacheMode::Feed, delta),
    );
    assert!(matches!(
        (first.unwrap(), second.unwrap()),
        (
            CacheCommitStatus::Accepted,
            CacheCommitStatus::AlreadyCommitted
        ) | (
            CacheCommitStatus::AlreadyCommitted,
            CacheCommitStatus::Accepted
        )
    ));
    assert!(matches!(
        f.commit(lease, BuildCacheMode::Feed, BuildCacheDelta::default())
            .await,
        Err(CacheCommitError::Conflict)
    ));

    let mut inspect = f.begin().await;
    for task in ["first-task", "new-task"] {
        assert_eq!(
            hashequiv::get(&mut inspect, f.domain, METHOD, task)
                .await
                .unwrap()
                .as_deref(),
            Some("canonical")
        );
    }
    let history: Vec<(String, i64)> = sqlx::query_as(
        "SELECT checksum, value FROM yocto_pr_values WHERE domain_id = $1 ORDER BY value",
    )
    .bind(f.domain)
    .fetch_all(&mut *inspect)
    .await
    .unwrap();
    assert_eq!(
        history,
        [
            ("original".to_owned(), 0),
            ("new".to_owned(), 1),
            ("original".to_owned(), 2),
        ]
    );
    inspect.commit().await.unwrap();
    f.db.close().await;
}

#[tokio::test]
async fn feed_reservation_excludes_other_jobs_across_transactions_until_commit_or_lease_loss() {
    let f = Fixture::new().await;
    let owner = f.job("owner", f.domain, true).await;
    let next = f.job("next", f.domain, true).await;
    let hash_job = f.job("hash-only", f.domain, true).await;
    let last = f.job("last", f.domain, true).await;

    assert!(matches!(
        f.commit(owner, BuildCacheMode::Feed, BuildCacheDelta::default())
            .await,
        Err(CacheCommitError::FeedNotStarted)
    ));
    let (left, right) = tokio::join!(f.start_feed(owner), f.start_feed(next));
    let (owner, next) = match (left, right) {
        (Ok(()), Err(CacheCommitError::FeedBusy)) => (owner, next),
        (Err(CacheCommitError::FeedBusy), Ok(())) => (next, owner),
        result => panic!("exactly one feed should own the domain: {result:?}"),
    };
    f.start_feed(owner).await.unwrap();
    assert!(matches!(
        f.start_feed(next).await,
        Err(CacheCommitError::FeedBusy)
    ));
    assert!(matches!(
        f.commit(owner, BuildCacheMode::HashOnly, BuildCacheDelta::default())
            .await,
        Err(CacheCommitError::InvalidDelta)
    ));
    assert_eq!(
        f.commit(
            hash_job,
            BuildCacheMode::HashOnly,
            BuildCacheDelta {
                hashes: &[equiv("hash-only", "uni")],
                ..BuildCacheDelta::default()
            },
        )
        .await
        .unwrap(),
        CacheCommitStatus::Accepted
    );

    assert!(
        expire_build_job_lease(f.pool(), owner.job.id)
            .await
            .unwrap()
    );
    f.start_feed(next).await.unwrap();
    assert!(matches!(
        f.commit(owner, BuildCacheMode::Feed, BuildCacheDelta::default())
            .await,
        Err(CacheCommitError::Fenced)
    ));
    assert!(matches!(
        f.start_feed(last).await,
        Err(CacheCommitError::FeedBusy)
    ));
    assert_eq!(
        f.commit(next, BuildCacheMode::Feed, BuildCacheDelta::default())
            .await
            .unwrap(),
        CacheCommitStatus::Accepted
    );
    f.start_feed(last).await.unwrap();
    assert_eq!(
        f.commit(next, BuildCacheMode::Feed, BuildCacheDelta::default())
            .await
            .unwrap(),
        CacheCommitStatus::AlreadyCommitted
    );
    f.db.close().await;
}

#[tokio::test]
async fn invalid_batch_rolls_back_hash_and_pr_without_poisoning_the_callers_transaction() {
    let f = Fixture::new().await;
    let lease = f.job("feed", f.domain, true).await;
    f.start_feed(lease).await.unwrap();
    let mut tx = f.begin().await;
    let changes = [step(VERSION, None, Some(revision("new", 0)))];
    let bad_hashes = [equiv("would-leak", "valid"), equiv("invalid", "")];
    assert!(matches!(
        commit_build_cache(
            &mut tx,
            lease,
            f.domain,
            BuildCacheMode::Feed,
            BuildCacheDelta {
                hashes: &bad_hashes,
                pr: &changes,
            },
        )
        .await,
        Err(CacheCommitError::Database(_))
    ));
    assert_eq!(
        pr::current_pr(&mut tx, f.domain, VERSION, ARCH)
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        commit_build_cache(
            &mut tx,
            lease,
            f.domain,
            BuildCacheMode::Feed,
            BuildCacheDelta {
                hashes: &[],
                pr: &[step(VERSION, None, Some(revision("skipped-zero", 1)))],
            },
        )
        .await,
        Err(CacheCommitError::InvalidDelta)
    ));
    assert_eq!(
        hashequiv::get(&mut tx, f.domain, METHOD, "would-leak")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        commit_build_cache(
            &mut tx,
            lease,
            f.domain,
            BuildCacheMode::Feed,
            BuildCacheDelta {
                hashes: &[equiv("valid", "uni")],
                pr: &changes,
            },
        )
        .await
        .unwrap(),
        CacheCommitStatus::Accepted
    );
    tx.commit().await.unwrap();
    f.db.close().await;
}

#[tokio::test]
async fn feed_commit_rechecks_local_pr_reads_against_other_writers() {
    let f = Fixture::new().await;
    let lease = f.job("feed", f.domain, true).await;
    let mut seed = f.begin().await;
    pr::get_pr(&mut seed, f.domain, VERSION, ARCH, "initial")
        .await
        .unwrap();
    seed.commit().await.unwrap();
    let mut read = f.begin().await;
    assert_eq!(
        read_build_pr(&mut read, lease, f.domain, VERSION, ARCH)
            .await
            .unwrap(),
        Some(("initial".into(), 0))
    );
    read.commit().await.unwrap();

    let mut competing = f.begin().await;
    assert_eq!(
        pr::get_pr(&mut competing, f.domain, VERSION, ARCH, "changed")
            .await
            .unwrap(),
        1
    );
    competing.commit().await.unwrap();

    let changes = [
        step("other-1.0", None, Some(revision("other", 0))),
        step(VERSION, Some(revision("initial", 0)), None),
    ];
    assert!(matches!(
        f.commit(
            lease,
            BuildCacheMode::Feed,
            BuildCacheDelta {
                hashes: &[],
                pr: &changes,
            },
        )
        .await,
        Err(CacheCommitError::PrChanged)
    ));
    let mut inspect = f.begin().await;
    assert_eq!(
        pr::current_pr(&mut inspect, f.domain, "other-1.0", ARCH)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        pr::current_pr(&mut inspect, f.domain, VERSION, ARCH)
            .await
            .unwrap(),
        Some(("changed".into(), 1))
    );
    inspect.commit().await.unwrap();
    f.db.close().await;
}

#[tokio::test]
async fn read_and_commit_fence_wrong_stage_attempt_generation_domains_and_inactive_jobs() {
    let f = Fixture::new().await;
    let good = f.job("good", f.domain, true).await;
    let ordinary = f.job("ordinary", f.domain, false).await;
    let mismatched = f.job("mismatched", f.other_domain, true).await;
    let expired = f.job("expired", f.domain, true).await;
    let cancelled = f.job("cancelled", f.domain, true).await;
    let scheduled = f.job("scheduled", f.domain, true).await;
    assert!(
        expire_build_job_lease(f.pool(), expired.job.id)
            .await
            .unwrap()
    );
    sqlx::query(
        "UPDATE build_jobs SET cancel_mode = 'kill', cancel_requested_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(cancelled.job.id.get())
    .execute(f.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE build_jobs SET state = 'scheduled', lease_id = NULL,
             lease_expires_at = NULL, session_id = NULL WHERE id = $1",
    )
    .bind(scheduled.job.id.get())
    .execute(f.pool())
    .await
    .unwrap();
    let id = good.job.id.get().try_into().unwrap();
    let generation = good.lease_id.get();
    for (lease, domain) in [
        (
            JobLease::from_wire(id, 1, generation + 1).unwrap(),
            f.domain,
        ),
        (JobLease::from_wire(id, 2, generation).unwrap(), f.domain),
        (ordinary, f.domain),
        (mismatched, f.domain),
        (good, f.other_domain),
        (expired, f.domain),
        (cancelled, f.domain),
        (scheduled, f.domain),
    ] {
        f.assert_fenced(lease, domain).await;
    }

    sqlx::query("UPDATE yocto_projects SET domain_id = $1 WHERE domain_id = $2")
        .bind(f.other_domain)
        .bind(f.domain)
        .execute(f.pool())
        .await
        .unwrap();
    f.assert_fenced(good, f.domain).await;
    f.assert_fenced(good, f.other_domain).await;
    f.start_feed_at(mismatched, f.other_domain).await.unwrap();
    f.db.close().await;
}

fn equiv<'a>(taskhash: &'a str, unihash: &'a str) -> HashChange<'a> {
    HashChange::Equivalence {
        method: METHOD,
        taskhash,
        unihash,
    }
}

fn revision(checksum: &str, value: i64) -> PrRevision<'_> {
    PrRevision { checksum, value }
}

fn step<'a>(
    version: &'a str,
    expected: Option<PrRevision<'a>>,
    append: Option<PrRevision<'a>>,
) -> PrChange<'a> {
    PrChange {
        version,
        pkgarch: ARCH,
        expected,
        append,
    }
}

struct Fixture {
    db: TestDb,
    repository: i64,
    repo_shard: i64,
    domain: i64,
    other_domain: i64,
}

impl Fixture {
    async fn new() -> Self {
        let db = TestDb::start().await;
        let (repository, repo_shard, domain, other_domain) = sqlx::query_as(
            "WITH shards AS (
                 INSERT INTO storage_shards (kind, name, internal_url, external_url)
                 VALUES ('src', 'src', 'https://src.internal', 'https://src.example'),
                        ('repo', 'repo', 'https://repo.internal', 'https://repo.example')
                 RETURNING id, kind
             ), project AS (
                 INSERT INTO projects (name, src_shard_id, repo_shard_id)
                 SELECT 'Composition', src.id, repo.id FROM shards src CROSS JOIN shards repo
                 WHERE src.kind = 'src' AND repo.kind = 'repo' RETURNING id, repo_shard_id
             ), domains AS (
                 INSERT INTO yocto_domains (name) VALUES ('build'), ('other') RETURNING id, name
             ), composition AS (
                 INSERT INTO yocto_projects (project_id, role, domain_id)
                 SELECT p.id, 'composition', d.id FROM project p CROSS JOIN domains d
                 WHERE d.name = 'build'
             ), repo AS (
                 INSERT INTO repositories (project_id, name)
                 SELECT id, 'standard' FROM project RETURNING id
             )
             SELECT repo.id, p.repo_shard_id, d.id, other.id
             FROM repo CROSS JOIN project p CROSS JOIN domains d CROSS JOIN domains other
             WHERE d.name = 'build' AND other.name = 'other'",
        )
        .fetch_one(db.db().pool())
        .await
        .expect("create composition and write domains");
        Self {
            db,
            repository,
            repo_shard,
            domain,
            other_domain,
        }
    }

    fn pool(&self) -> &PgPool {
        self.db.db().pool()
    }

    async fn begin(&self) -> PgTransaction<'_> {
        self.pool().begin().await.expect("begin cache transaction")
    }

    async fn job(&self, name: &str, domain: i64, yocto: bool) -> JobLease {
        let (id, lease): (i64, i64) = sqlx::query_as(
            "INSERT INTO build_jobs (repository_id, arch, package_name, repo_shard_id,
                 job_name, srcmd5, versrel, bcnt, epoch, kind, buildinfo, task_spec, state,
                 attempt, lease_id, lease_expires_at, session_id, worker_id)
             VALUES ($1, $2, $3, $4, $3, '0123456789abcdef0123456789abcdef', '1-1', 1, 1,
                 CASE WHEN $5 THEN 'yocto_build' ELSE 'package' END,
                 CASE WHEN NOT $5 THEN '<buildinfo/>' END,
                 CASE WHEN $5 THEN jsonb_build_object(
                     'execution', jsonb_build_object('domain_chain', jsonb_build_array($6::bigint))
                 ) END,
                 'dispatched', 1, nextval('build_job_lease_seq'),
                 clock_timestamp() + interval '5 minutes', 'session', 'worker')
             RETURNING id, lease_id",
        )
        .bind(self.repository)
        .bind(ARCH)
        .bind(name)
        .bind(self.repo_shard)
        .bind(yocto)
        .bind(domain)
        .fetch_one(self.pool())
        .await
        .expect("create leased job");
        JobLease::from_wire(
            id.try_into().expect("positive job ID"),
            1,
            lease.try_into().expect("positive lease ID"),
        )
        .expect("valid job lease")
    }

    async fn start_feed(&self, lease: JobLease) -> Result<(), CacheCommitError> {
        self.start_feed_at(lease, self.domain).await
    }

    async fn start_feed_at(&self, lease: JobLease, domain: i64) -> Result<(), CacheCommitError> {
        let mut tx = self.begin().await;
        let result = begin_build_cache(&mut tx, lease, domain, BuildCacheMode::Feed).await;
        tx.commit().await.expect("commit feed start");
        result
    }

    async fn commit(
        &self,
        lease: JobLease,
        mode: BuildCacheMode,
        delta: BuildCacheDelta<'_>,
    ) -> Result<CacheCommitStatus, CacheCommitError> {
        let mut tx = self.begin().await;
        let result = commit_build_cache(&mut tx, lease, self.domain, mode, delta).await;
        tx.commit().await.expect("commit cache transaction");
        result
    }

    async fn assert_fenced(&self, lease: JobLease, domain: i64) {
        let mut tx = self.begin().await;
        assert!(matches!(
            read_build_pr(&mut tx, lease, domain, VERSION, ARCH).await,
            Err(CacheCommitError::Fenced)
        ));
        assert!(matches!(
            commit_build_cache(
                &mut tx,
                lease,
                domain,
                BuildCacheMode::HashOnly,
                BuildCacheDelta::default(),
            )
            .await,
            Err(CacheCommitError::Fenced)
        ));
        tx.commit().await.expect("commit after fenced operations");
    }
}
