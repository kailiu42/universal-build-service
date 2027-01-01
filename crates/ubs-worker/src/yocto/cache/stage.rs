use std::{
    collections::{BTreeSet, HashSet},
    fs::Permissions,
    io::{BufReader, Read as _},
    os::unix::fs::PermissionsExt as _,
    path::Path,
};

use anyhow::{Context as _, Result, ensure};
use ruzstd::decoding::StreamingDecoder;
use serde::{Deserialize, Serialize};
use tokio::fs::{self, File};
use ubs_model::{types::Sha256, yocto::YoctoPlanOutput};
use ubs_proto::worker::v1::{YoctoInputKind, YoctoInputRef, YoctoTask};
use ubs_storage_client::{
    cache::{
        CacheClass, CacheDelta, CacheKey, CachePrRevision, CacheQuery, CacheQueryResult,
        CacheTaskKey,
    },
    worker::{CacheClient, CacheError, CapabilitySource, DataPlaneError},
};

use super::{LimitedFile, READ_ONLY, domains, private_dir};

const MAX_PLAN_BYTES: u64 = 64 * 1024 * 1024;
const BATCH: usize = 256;

#[derive(Serialize)]
struct Seed<'a> {
    schema_version: u8,
    hashes: Vec<Mapping<'a>>,
    pr: Option<Vec<PrSeed<'a>>>,
}

#[derive(Serialize)]
struct Mapping<'a> {
    method: &'a str,
    taskhash: &'a str,
    unihash: String,
}

#[derive(Serialize)]
struct PrSeed<'a> {
    version: &'a str,
    pkgarch: &'a str,
    current: Option<CachePrRevision>,
}

/// Prepare a private, immutable mirror and the native services' per-job seeds.
pub(in crate::yocto) async fn prepare(
    client: &CacheClient,
    cap: &impl CapabilitySource,
    task: &YoctoTask,
    work: &Path,
    mirror: &Path,
    max_bytes: u64,
) -> Result<u64> {
    private_dir(mirror)?;
    let domains = domains(task)?;
    let domain = domains[0];
    let mut plans = task
        .inputs
        .iter()
        .filter(|input| input.kind == YoctoInputKind::Plan as i32);
    let plan = plans.next().context("missing frozen Yocto plan")?;
    ensure!(
        plans.next().is_none() && plan.domain == domain,
        "invalid frozen Yocto plan"
    );
    let plan = read_plan(client, cap, plan, work, max_bytes).await?;

    ensure!(
        matches!(
            client.query_cache(domain, &CacheQuery::Begin, cap).await?,
            CacheQueryResult::Begun
        ),
        "cachestore returned the wrong Yocto reservation response"
    );
    let context = task
        .execution
        .as_ref()
        .context("missing frozen Yocto context")?;
    stage_lookup(
        client,
        cap,
        &plan,
        StageInput {
            domains,
            ignore_sstate: &task.ignore_sstate,
            feed_enabled: context.feed_enabled,
            work,
            mirror,
            max_bytes,
        },
    )
    .await
}

pub(in crate::yocto) async fn read_plan(
    client: &CacheClient,
    cap: &impl CapabilitySource,
    plan: &YoctoInputRef,
    work: &Path,
    max_bytes: u64,
) -> Result<YoctoPlanOutput> {
    let key = CacheKey::new(plan.domain, CacheClass::Plan, &plan.path)?;
    let digest: Sha256 = plan.sha256.parse()?;
    let temp = tempfile::NamedTempFile::new_in(work)?;
    read_object(
        client,
        cap,
        &key,
        &digest,
        &temp,
        MAX_PLAN_BYTES.min(max_bytes),
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let decoder = StreamingDecoder::new_with_max_window_size(
            BufReader::new(temp.reopen()?),
            MAX_PLAN_BYTES,
        )
        .map_err(|error| anyhow::anyhow!("invalid Yocto plan compression: {error}"))?;
        let decoder = BufReader::new(decoder.take(MAX_PLAN_BYTES + 1));
        let mut json = serde_json::Deserializer::from_reader(decoder);
        let plan = YoctoPlanOutput::deserialize(&mut json)?;
        json.end()?;
        Ok::<_, anyhow::Error>(plan)
    })
    .await?
}

pub(in crate::yocto) async fn read_object(
    client: &CacheClient,
    cap: &impl CapabilitySource,
    key: &CacheKey,
    digest: &Sha256,
    temp: &tempfile::NamedTempFile,
    remaining: u64,
) -> Result<()> {
    let mut sink = LimitedFile {
        file: File::from_std(temp.reopen()?),
        remaining,
    };
    client.read(key, digest, cap, &mut sink).await?;
    Ok(())
}

pub(in crate::yocto) struct StageInput<'a> {
    pub domains: &'a [i64],
    pub ignore_sstate: &'a [String],
    pub feed_enabled: bool,
    pub work: &'a Path,
    pub mirror: &'a Path,
    pub max_bytes: u64,
}

pub(in crate::yocto) async fn stage_lookup(
    client: &CacheClient,
    cap: &impl CapabilitySource,
    plan: &YoctoPlanOutput,
    input: StageInput<'_>,
) -> Result<u64> {
    let StageInput {
        domains,
        ignore_sstate,
        feed_enabled,
        work,
        mirror,
        max_bytes,
    } = input;
    let domain = *domains
        .first()
        .context("missing frozen Yocto cache domain")?;
    let ignored: HashSet<_> = ignore_sstate.iter().map(String::as_str).collect();
    let mut requests = Vec::new();
    let mut series = BTreeSet::new();
    for unit in &plan.units {
        if feed_enabled {
            series.extend(
                unit.pr_series
                    .iter()
                    .map(|pr| (pr.version.as_str(), pr.pkgarch.as_str())),
            );
        }
        if !ignored.contains(unit.pn.as_str()) {
            requests.extend(unit.sstate.values());
        }
    }

    let mut remaining = max_bytes;
    let mut hashes = Vec::new();
    let mut staged = HashSet::new();
    let mut mappings = HashSet::new();
    for batch in requests.chunks(BATCH) {
        let keys = batch
            .iter()
            .map(|task| CacheTaskKey {
                method: task.method.clone(),
                taskhash: task.taskhash.to_string(),
            })
            .collect();
        let CacheQueryResult::Tasks(matches) = client
            .query_cache(domain, &CacheQuery::Tasks(keys), cap)
            .await?
        else {
            anyhow::bail!("cachestore returned the wrong Yocto mapping response");
        };
        ensure!(
            matches.len() == batch.len(),
            "incomplete Yocto mapping response"
        );
        for (spec, hit) in batch.iter().zip(matches) {
            let Some(hit) = hit else { continue };
            let unihash: Sha256 = hit.parse()?;
            let path = archive_path(spec.path.as_str(), spec.unihash.as_str(), unihash.as_str())?;
            if staged.insert(path.clone()) {
                // The archive is optional; an object expiring between plan and
                // build is a native miss. A corrupt response is not a miss.
                if object(client, cap, domains, mirror, &path, &mut remaining).await? {
                    object(
                        client,
                        cap,
                        domains,
                        mirror,
                        &format!("{path}.siginfo"),
                        &mut remaining,
                    )
                    .await?;
                }
            }
            if mappings.insert((spec.method.as_str(), spec.taskhash.as_str())) {
                hashes.push(Mapping {
                    method: &spec.method,
                    taskhash: spec.taskhash.as_str(),
                    unihash: hit,
                });
            }
        }
    }
    let pr = if feed_enabled {
        let mut seeds = Vec::with_capacity(series.len());
        for (version, pkgarch) in series {
            let query = CacheQuery::Pr {
                version: version.to_owned(),
                pkgarch: pkgarch.to_owned(),
            };
            let CacheQueryResult::Pr(current) = client.query_cache(domain, &query, cap).await?
            else {
                anyhow::bail!("cachestore returned the wrong Yocto PR response");
            };
            seeds.push(PrSeed {
                version,
                pkgarch,
                current,
            });
        }
        Some(seeds)
    } else {
        None
    };
    let seed = serde_json::to_vec(&Seed {
        schema_version: 1,
        hashes,
        pr,
    })?;
    let size = seed.len() as u64;
    ensure!(
        size <= MAX_PLAN_BYTES && size <= remaining,
        "Yocto seed exceeds disk limit"
    );
    fs::write(work.join("cache-seed.json"), seed).await?;
    Ok(max_bytes - remaining + size)
}

async fn object(
    client: &CacheClient,
    cap: &impl CapabilitySource,
    domains: &[i64],
    mirror: &Path,
    path: &str,
    remaining: &mut u64,
) -> Result<bool> {
    for &domain in domains {
        let key = CacheKey::new(domain, CacheClass::Sstate, path)?;
        let temp = tempfile::NamedTempFile::new_in(mirror)?;
        let mut sink = LimitedFile {
            file: File::from_std(temp.reopen()?),
            remaining: *remaining,
        };
        match client.read_sstate_by_name(&key, cap, &mut sink).await {
            Ok(meta) => {
                sink.file
                    .set_permissions(Permissions::from_mode(READ_ONLY))
                    .await?;
                drop(sink);
                let dest = mirror.join(key.path().as_str());
                fs::create_dir_all(dest.parent().context("missing sstate parent")?).await?;
                temp.persist_noclobber(dest)?;
                *remaining -= meta.size;
                return Ok(true);
            }
            Err(CacheError::Transfer(DataPlaneError::NotFound)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

fn archive_path(path: &str, before: &str, after: &str) -> Result<String> {
    let (dirs, file) = path
        .rsplit_once('/')
        .context("missing native sstate directory")?;
    let (prefix, tail) = file
        .rsplit_once(before)
        .context("missing native sstate signature")?;
    let old = format!("{}/{}", &before[..2], &before[2..4]);
    let new = format!("{}/{}", &after[..2], &after[2..4]);
    let namespace = dirs
        .strip_suffix(&old)
        .context("invalid native sstate fanout")?;
    ensure!(
        namespace.is_empty() || namespace.ends_with('/'),
        "invalid sstate namespace"
    );
    Ok(format!("{namespace}{new}/{prefix}{after}{tail}"))
}

pub(in crate::yocto) async fn commit(
    client: &CacheClient,
    cap: &impl CapabilitySource,
    task: &YoctoTask,
    work: &Path,
) -> Result<()> {
    let domain = domains(task)?[0];
    // The stopped sandbox owns this directory's contents. Open by fixed
    // basename without following links or blocking on a sandbox-created FIFO.
    let fd = rustix::fs::open(
        work.join("cache-delta.json"),
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )?;
    let file = std::fs::File::from(fd);
    let stat = file.metadata()?;
    ensure!(
        stat.is_file() && stat.len() < MAX_PLAN_BYTES,
        "invalid native cache delta file"
    );
    let delta: CacheDelta = serde_json::from_reader(BufReader::new(file.take(MAX_PLAN_BYTES)))?;
    client.commit_cache(domain, &delta, cap).await?;
    Ok(())
}

#[cfg(test)]
mod round_trip;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_archive_keeps_native_namespace_and_replaces_signature_and_fanout() -> Result<()> {
        let before = "aabb".repeat(16);
        let after = "cdef".repeat(16);
        let path = format!("universal-gcc/aa/bb/sstate:demo:machine:{before}_deploy.tar.zst");
        assert_eq!(
            archive_path(&path, &before, &after)?,
            format!("universal-gcc/cd/ef/sstate:demo:machine:{after}_deploy.tar.zst")
        );
        assert!(archive_path(&path.replace("/aa/bb/", "/aa/zz/"), &before, &after).is_err());
        Ok(())
    }
}
