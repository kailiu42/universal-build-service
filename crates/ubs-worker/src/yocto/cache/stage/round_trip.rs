use std::{
    os::unix::fs::PermissionsExt as _,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use rcgen::{KeyPair, PKCS_ED25519};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::{PgPool, types::Json};
use tokio::fs;
use ubs_cachestore::{CacheStore, router};
use ubs_db::testing::{TestDb, yocto_execution};
use ubs_filestore::{Volume, VolumeIdentity, VolumeOptions};
use ubs_model::yocto::{
    YoctoInputKind, YoctoInputRef, YoctoJobMode, YoctoJobSpec, YoctoPackageKind, YoctoPlanOutput,
    YoctoPlanSstate, YoctoPlanUnit, YoctoSchemaVersion,
};
use ubs_proto::{
    capability::{CapabilityKeyring, CapabilitySigner, CapabilityToken},
    worker::v1::{CacheGrant, CapabilityClaims},
};
use ubs_storage_client::{
    cache::{CacheClass, CacheDelta, CacheHashChange, CacheKey},
    server::auth::{AuthError, CallerAuthenticator, ServiceTokenVerifier, Verification},
    worker::CacheClient,
};

use super::{StageInput, commit, prepare, stage_lookup};
use crate::{gateway::tests::support::serve_https, yocto::cache::writeback};

const MAX_BYTES: u64 = 1024 * 1024;
const METHOD: &str = "oe.sstatesig.OEOuthashBasic";
const WORKER: &str = "stage-test-worker";
const KEY: &str = "stage-test";
const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn stage_round_trips_native_sstate_between_build_leases() -> Result<()> {
    let db = TestDb::start().await;
    let pool = db.db().pool();
    let (repository, shard, domain) = seed_composition(pool).await?;
    let volume = tempfile::tempdir()?;
    let store = CacheStore::new(
        Volume::open(
            volume.path(),
            VolumeIdentity::new("cache", "stage-test"),
            VolumeOptions::default(),
        )
        .await?,
    );
    let kept = NativeEntry::new("keep", "0123", "abcd", "9876");
    let ignored = NativeEntry::new("ignore", "4567", "ef01", "2345");
    let plan = YoctoPlanOutput {
        schema_version: YoctoSchemaVersion::V1,
        units: vec![kept.plan_unit()?, ignored.plan_unit()?],
        skipped_targets: Default::default(),
    };
    let input = seed_plan(&store, domain, &plan).await?;
    let key = KeyPair::generate_for(&PKCS_ED25519)?;
    let signer = CapabilitySigner::from_pkcs8_pem(KEY, &key.serialize_pem())?;
    let keyring = CapabilityKeyring::from_pem_entries([(KEY, key.public_key_pem())])?;
    let app = router(
        store,
        pool.clone(),
        CallerAuthenticator::new(keyring, NoServiceAccess),
        MAX_BYTES,
    );
    let (origin, ca, server) = serve_https(app).await;
    let client = CacheClient::builder(&origin)?
        .ca_pem(ca.as_bytes())
        .connect_timeout(LIMIT)
        .read_timeout(LIMIT)
        .create_timeout(LIMIT)
        .build()?;

    let first = tempfile::tempdir()?;
    let first_mirror = first.path().join("mirror");
    let mut execution = yocto_execution();
    execution.domain_chain = vec![domain];
    let mut spec = YoctoJobSpec {
        version: YoctoSchemaVersion::V1,
        plan_id: 1,
        mode: YoctoJobMode::Batch,
        mode_reason: None,
        execution: Some(execution),
        inputs: vec![input],
        ignore_sstate: Vec::new(),
        check_policy: Default::default(),
    };
    let first_cap = build_lease(
        pool,
        &signer,
        (repository, shard, domain),
        "producer",
        &spec,
    )
    .await?;
    let first_task =
        ubs_proto::yocto::task(spec.clone(), [], |_| Some("https://sources.example".into()))?;
    prepare(
        &client,
        &first_cap,
        &first_task,
        first.path(),
        &first_mirror,
        MAX_BYTES,
    )
    .await
    .context("prepare cold producer")?;
    assert_eq!(read_seed(first.path()).await?, seed(&[]));

    let native = first.path().join("sstate-cache");
    kept.write_native(&native).await?;
    ignored.write_native(&native).await?;
    let delta = CacheDelta {
        hashes: vec![kept.mapping(), ignored.mapping()],
        pr: Vec::new(),
    };
    fs::write(
        first.path().join("cache-delta.json"),
        serde_json::to_vec(&delta)?,
    )
    .await?;
    writeback(
        &client,
        &first_cap,
        &first_task,
        first.path(),
        &first.path().join("spool"),
        MAX_BYTES,
    )
    .await
    .context("publish producer's native sstate")?;
    commit(&client, &first_cap, &first_task, first.path())
        .await
        .context("commit producer's cache delta")?;

    let second = tempfile::tempdir()?;
    let second_mirror = second.path().join("mirror");
    spec.ignore_sstate = vec![ignored.pn.into()];
    let second_cap = build_lease(
        pool,
        &signer,
        (repository, shard, domain),
        "consumer",
        &spec,
    )
    .await?;
    let second_task = ubs_proto::yocto::task(spec, [], |_| Some("https://sources.example".into()))?;
    prepare(
        &client,
        &second_cap,
        &second_task,
        second.path(),
        &second_mirror,
        MAX_BYTES,
    )
    .await
    .context("hydrate separate consumer")?;
    kept.assert_mirrored(&second_mirror).await?;
    assert!(!fs::try_exists(second_mirror.join(ignored.published_path())).await?);
    assert!(!fs::try_exists(second_mirror.join(ignored.siginfo_path())).await?);
    assert_eq!(read_seed(second.path()).await?, seed(&[&kept]));

    // Positive control: the same consumer lease sees the ignored PN's archive,
    // siginfo and mapping when the filter is removed. Reuse the cold mirror
    // rather than writing into the consumer's mirror.
    stage_lookup(
        &client,
        &second_cap,
        &plan,
        StageInput {
            domains: &[domain],
            ignore_sstate: &[],
            feed_enabled: false,
            work: first.path(),
            mirror: &first_mirror,
            max_bytes: MAX_BYTES,
        },
    )
    .await
    .context("hydrate unfiltered control")?;
    kept.assert_mirrored(&first_mirror).await?;
    ignored.assert_mirrored(&first_mirror).await?;
    assert_eq!(read_seed(first.path()).await?, seed(&[&kept, &ignored]));

    server.abort();
    let _ = server.await;
    db.close().await;
    Ok(())
}

struct NativeEntry {
    pn: &'static str,
    taskhash: String,
    planned_hash: String,
    published_hash: String,
}

impl NativeEntry {
    fn new(pn: &'static str, taskhash: &str, planned: &str, published: &str) -> Self {
        Self {
            pn,
            taskhash: taskhash.repeat(16),
            planned_hash: planned.repeat(16),
            published_hash: published.repeat(16),
        }
    }

    fn plan_unit(&self) -> Result<YoctoPlanUnit> {
        Ok(YoctoPlanUnit {
            unit: format!("fixture-{}", self.pn).parse()?,
            pn: self.pn.into(),
            kind: YoctoPackageKind::Recipe,
            layer: "Composition:meta".parse()?,
            recipe_path: format!("recipes/{}.bb", self.pn).parse()?,
            appends: Vec::new(),
            signature: self.planned_hash.parse()?,
            dependencies: Vec::new(),
            missing_sstate: Vec::new(),
            sstate: [(
                "do_deploy".into(),
                YoctoPlanSstate {
                    method: METHOD.into(),
                    taskhash: self.taskhash.parse()?,
                    unihash: self.planned_hash.parse()?,
                    path: self.path(&self.planned_hash).parse()?,
                },
            )]
            .into(),
            pr_series: Vec::new(),
            downloads: Vec::new(),
            skip_reason: None,
            reason: None,
        })
    }

    fn path(&self, hash: &str) -> String {
        format!(
            "universal-gcc/{}/{}/sstate:{}:qemux86-64:{hash}_deploy.tar.zst",
            &hash[..2],
            &hash[2..4],
            self.pn,
        )
    }

    fn published_path(&self) -> String {
        self.path(&self.published_hash)
    }

    fn siginfo_path(&self) -> String {
        format!("{}.siginfo", self.published_path())
    }

    fn mapping(&self) -> CacheHashChange {
        CacheHashChange::Equivalence {
            method: METHOD.into(),
            taskhash: self.taskhash.clone(),
            unihash: self.published_hash.clone(),
        }
    }

    async fn write_native(&self, native: &Path) -> Result<()> {
        let dest = native.join(self.published_path());
        fs::create_dir_all(dest.parent().context("native archive parent")?).await?;
        let payload = self.pn.as_bytes();
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(payload.len() as u64);
        tar.append_data(&mut header, "deploy-output", payload)?;
        fs::write(
            dest,
            compress_to_vec(tar.into_inner()?.as_slice(), CompressionLevel::Fastest),
        )
        .await?;
        fs::write(native.join(self.siginfo_path()), self.taskhash.as_bytes()).await?;
        Ok(())
    }

    async fn assert_mirrored(&self, mirror: &Path) -> Result<()> {
        let archive = mirror.join(self.published_path());
        let compressed = std::fs::File::open(&archive)
            .with_context(|| format!("missing mirrored archive {}", archive.display()))?;
        let decoder = ruzstd::decoding::StreamingDecoder::new(compressed)
            .map_err(|error| anyhow::anyhow!("invalid mirrored archive: {error}"))?;
        let mut tar = tar::Archive::new(decoder);
        let mut files = tar.entries()?;
        let mut file = files.next().context("missing deploy output")??;
        assert_eq!(file.path()?.as_ref(), Path::new("deploy-output"));
        let mut payload = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut payload)?;
        assert_eq!(payload, self.pn.as_bytes());
        assert!(files.next().is_none());

        let siginfo = mirror.join(self.siginfo_path());
        assert_eq!(fs::read(&siginfo).await?, self.taskhash.as_bytes());
        for path in [archive, siginfo] {
            assert_eq!(fs::metadata(path).await?.permissions().mode() & 0o222, 0);
        }
        assert!(!fs::try_exists(mirror.join(self.path(&self.planned_hash))).await?);
        Ok(())
    }
}

async fn read_seed(work: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(
        &fs::read(work.join("cache-seed.json")).await?,
    )?)
}

fn seed(entries: &[&NativeEntry]) -> Value {
    let hashes: Vec<_> = entries
        .iter()
        .map(|entry| {
            json!({
                "method": METHOD, "taskhash": entry.taskhash, "unihash": entry.published_hash,
            })
        })
        .collect();
    json!({"schema_version": 1, "hashes": hashes, "pr": null})
}

async fn seed_plan(
    store: &CacheStore,
    domain: i64,
    plan: &YoctoPlanOutput,
) -> Result<YoctoInputRef> {
    let bytes = compress_to_vec(
        serde_json::to_vec(plan)?.as_slice(),
        CompressionLevel::Fastest,
    );
    let sha256 = hex::encode(Sha256::digest(&bytes)).parse()?;
    let path = format!("{sha256}.json.zst");
    let key = CacheKey::new(domain, CacheClass::Plan, &path)?;
    let mut writer = store.stage().await?;
    writer.write_chunk(&bytes).await?;
    store.publish(writer, &key, None).await?;
    Ok(YoctoInputRef {
        domain,
        kind: YoctoInputKind::Plan,
        path,
        sha256,
    })
}

async fn seed_composition(pool: &PgPool) -> Result<(i64, i64, i64)> {
    Ok(sqlx::query_as(
        "WITH shards AS (
             INSERT INTO storage_shards (kind, name, internal_url, external_url)
             VALUES ('src', 'src', 'https://src.internal', 'https://src.example'),
                    ('repo', 'repo', 'https://repo.internal', 'https://repo.example')
             RETURNING id, kind
         ), project AS (
             INSERT INTO projects (name, src_shard_id, repo_shard_id)
             SELECT 'Composition', src.id, repo.id FROM shards src CROSS JOIN shards repo
             WHERE src.kind = 'src' AND repo.kind = 'repo' RETURNING id, repo_shard_id
         ), domain AS (
             INSERT INTO yocto_domains (name) VALUES ('stage-test') RETURNING id
         ), composition AS (
             INSERT INTO yocto_projects (project_id, role, domain_id)
             SELECT project.id, 'composition', domain.id FROM project CROSS JOIN domain
         ), repo AS (
             INSERT INTO repositories (project_id, name)
             SELECT id, 'standard' FROM project RETURNING id
         )
         SELECT repo.id, project.repo_shard_id, domain.id
         FROM repo CROSS JOIN project CROSS JOIN domain",
    )
    .fetch_one(pool)
    .await?)
}

async fn build_lease(
    pool: &PgPool,
    signer: &CapabilitySigner,
    (repository, shard, domain): (i64, i64, i64),
    job_name: &str,
    spec: &YoctoJobSpec,
) -> Result<CapabilityToken> {
    let (job_id, lease_id): (i64, i64) = sqlx::query_as(
        "INSERT INTO build_jobs (repository_id, arch, package_name, repo_shard_id,
             job_name, srcmd5, versrel, bcnt, epoch, kind, task_spec, state, attempt,
             lease_id, lease_expires_at, session_id, worker_id)
         VALUES ($1, 'x86_64', $3, $2, $3, $4, '', 0, 1, 'yocto_build', $5, 'building', 1,
                 nextval('build_job_lease_seq'), clock_timestamp() + interval '5 minutes',
                 'stage-test-session', $6)
         RETURNING id, lease_id",
    )
    .bind(repository)
    .bind(shard)
    .bind(job_name)
    .bind(spec.inputs[0].sha256.as_str())
    .bind(Json(spec))
    .bind(WORKER)
    .fetch_one(pool)
    .await?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    Ok(signer.issue(&CapabilityClaims {
        job_id: job_id.try_into()?,
        attempt: 1,
        lease_id: lease_id.try_into()?,
        worker_id: WORKER.into(),
        issued_at: now,
        not_after: now + 300,
        caches: vec![CacheGrant {
            domain,
            read: true,
            write: true,
        }],
        ..Default::default()
    })?)
}

struct NoServiceAccess;

impl ServiceTokenVerifier for NoServiceAccess {
    fn verify<'a>(&'a self, _: &'a str) -> Verification<'a> {
        Box::pin(async { Err(AuthError::Forbidden) })
    }
}
