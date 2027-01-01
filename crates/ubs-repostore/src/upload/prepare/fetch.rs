//! Match staged downloads to the exact plan selected when fetch was enqueued.

use std::collections::{BTreeMap, BTreeSet};

use ubs_db::yocto::{domains, downloads::MAX_FETCH_FAILURES};
use ubs_model::{
    egress::EgressOrigin,
    types::Sha256,
    yocto::{LayerPath, YoctoDownloadRequirement, YoctoFetchOutput, YoctoFetchedDownload},
};
use ubs_storage_client::{
    cache::{CacheKey, CacheMetadata},
    worker::CacheError,
};

use crate::importer::yocto::plan::load_digest;

use super::{
    ApiError, REPORT_BYTES, Staged, Verified, cache_error, db_error, fenced,
    invalid_yocto_manifest, manifest_storage_error, scm, tasks, unavailable,
};

pub(super) struct Download {
    pub(super) path: LayerPath,
    pub(super) sha256: Sha256,
    pub(super) size: i64,
    pub(super) origin: EgressOrigin,
    pub(super) private: bool,
}

pub(super) async fn verify(
    staged: &Staged<'_>,
    assignment: &tasks::Assignment,
    domain: i64,
) -> Result<Verified, ApiError> {
    let cache = staged.state.plan_cache.as_ref().ok_or_else(unavailable)?;
    let writer = &cache.prepare.as_ref().ok_or_else(unavailable)?.fetch_writer;
    let baseline = assignment
        .baseline
        .as_ref()
        .filter(|baseline| baseline.context_id == assignment.task.context_id)
        .ok_or_else(fenced)?;
    let bytes = staged.read("downloads.json", REPORT_BYTES).await?;
    let report: YoctoFetchOutput =
        serde_json::from_slice(&bytes).map_err(|_| invalid_yocto_manifest())?;
    if report.downloads.len() > super::MAX_RESULT_FILES
        || report.failures.len() > MAX_FETCH_FAILURES
    {
        return Err(invalid_yocto_manifest());
    }
    let graph = load_digest(
        staged.state,
        domain,
        baseline.plan_id,
        &baseline.blob_sha256,
    )
    .await
    .map_err(|_| unavailable())?;
    let objects = graph.output().download_objects().map_err(db_error)?;
    let mut requirements = BTreeMap::<&LayerPath, Vec<(&str, &YoctoDownloadRequirement)>>::new();
    for unit in graph
        .output()
        .units
        .iter()
        .filter(|unit| unit.skip_reason.is_none())
    {
        for need in &unit.downloads {
            requirements
                .entry(&need.filename)
                .or_default()
                .push((unit.pn.as_str(), need));
        }
    }
    let mut reported = BTreeMap::new();
    let mut artifacts = BTreeSet::new();
    for item in &report.downloads {
        if !requirements.contains_key(&item.filename)
            || reported.insert(&item.filename, item).is_some()
        {
            return Err(invalid_yocto_manifest());
        }
        artifacts.insert(&item.sha256);
    }
    if staged.files.iter().any(|file| {
        !matches!(file.name.as_str(), "logfile" | "downloads.json")
            && (file.name.strip_prefix("download-") != Some(file.sha256.as_str())
                || !artifacts.contains(&file.sha256))
    }) {
        return Err(invalid_yocto_manifest());
    }
    let mut downloads = Vec::new();
    let mut failures = BTreeMap::new();
    if !report.failures.is_empty() {
        for unit in &graph.output().units {
            if unit.skip_reason.is_none()
                && super::recipe_name(&unit.pn)
                && report.failures.contains_key(&unit.pn)
            {
                failures
                    .entry(unit.pn.clone())
                    .or_insert_with(|| "BitBake reported a fetch failure".to_owned());
            }
        }
    }
    let read_domains = if reported.len() < requirements.len() {
        let mut conn = staged.state.db.pool().acquire().await.map_err(db_error)?;
        domains::ancestors(&mut conn, domain)
            .await
            .map_err(db_error)?
    } else {
        Vec::new()
    };
    for (filename, needs) in requirements {
        let object = &objects[filename];
        let Some(item) = reported.get(filename).copied() else {
            let mut present = false;
            for read_domain in std::iter::once(domain).chain(read_domains.iter().map(|row| row.id))
            {
                let key = CacheKey::planned_download(read_domain, object)
                    .map_err(manifest_storage_error)?;
                if cache
                    .client
                    .head_internal(&key, &cache.credential)
                    .await
                    .map_err(cache_error)?
                    .is_some_and(|stored| {
                        object
                            .sha256
                            .as_ref()
                            .is_none_or(|hash| hash == &stored.sha256)
                    })
                {
                    present = true;
                    break;
                }
            }
            if !present {
                fail(&mut failures, &needs, "download missing from fetch output");
            }
            continue;
        };
        let Some(origin) = planned_origin(item, &needs) else {
            fail(
                &mut failures,
                &needs,
                "download source does not match the pinned plan",
            );
            continue;
        };
        let name = format!("download-{}", item.sha256.as_str());
        if staged
            .file(&name)
            .is_none_or(|file| file.size != item.size || file.sha256 != item.sha256)
        {
            fail(
                &mut failures,
                &needs,
                "staged download does not match the fetch report",
            );
            continue;
        }
        let path = staged.state.root.join(staged.path(&name)?.as_str());
        let revisions: Vec<_> = needs.iter().flat_map(|(_, need)| &need.revisions).collect();
        let mut metadata = CacheMetadata {
            size: item.size,
            sha256: item.sha256.clone(),
        };
        let mirror;
        let path = if revisions.is_empty() {
            if object.sha256.as_ref() != Some(&item.sha256) {
                fail(
                    &mut failures,
                    &needs,
                    "download checksum does not match the pinned plan",
                );
                continue;
            }
            path
        } else {
            mirror = match scm::verify(
                &staged.state.root,
                &path,
                &revisions,
                staged.state.max_object_bytes,
            )
            .await
            {
                Ok(mirror) => mirror,
                Err(_) => {
                    fail(
                        &mut failures,
                        &needs,
                        "SCM mirror does not contain the pinned revisions",
                    );
                    continue;
                }
            };
            metadata = mirror.metadata.clone();
            mirror.path()
        };
        let Ok(size) = i64::try_from(metadata.size) else {
            fail(&mut failures, &needs, "download size exceeds audit limit");
            continue;
        };
        let key = CacheKey::planned_download(domain, object).map_err(manifest_storage_error)?;
        match cache
            .client
            .create_download(&key, &metadata, writer, staged.capability, &path)
            .await
        {
            Ok(_) => downloads.push(Download {
                path: object.object_path.clone(),
                sha256: metadata.sha256,
                size,
                origin,
                // The lease does not prove the source was accessed anonymously.
                private: true,
            }),
            Err(CacheError::Conflict)
                if !revisions.is_empty()
                    && cache
                        .client
                        .head_internal(&key, &cache.credential)
                        .await
                        .map_err(cache_error)?
                        .is_some() => {}
            Err(CacheError::Conflict) => {
                fail(
                    &mut failures,
                    &needs,
                    "download mirror contains different content",
                );
            }
            Err(error) => return Err(cache_error(error)),
        }
    }
    Ok(Verified::Fetch {
        domain,
        downloads,
        failures,
    })
}

fn planned_origin(
    item: &YoctoFetchedDownload,
    needs: &[(&str, &YoctoDownloadRequirement)],
) -> Option<EgressOrigin> {
    let source = needs
        .iter()
        .map(|(_, need)| *need)
        .find(|need| need.source_uri == item.source_uri)?;
    let base = source_base(&source.source_uri);
    if needs
        .iter()
        .any(|(_, need)| !need.revisions.is_empty() && source_base(&need.source_uri) != base)
    {
        return None;
    }
    let (scheme, rest) = base.split_once("://")?;
    let normalized = match scheme {
        "https" | "http" | "git" => format!("https://{rest}"),
        "ssh" => format!("https://{}", rest.strip_prefix("git@")?),
        _ => return None,
    };
    let url = url::Url::parse(&normalized).ok()?;
    EgressOrigin::new(url.host_str()?.to_owned(), url.port().unwrap_or(443)).ok()
}

fn source_base(uri: &str) -> &str {
    uri.split_once(';').map_or(uri, |(base, _)| base)
}

fn fail(
    failures: &mut BTreeMap<String, String>,
    needs: &[(&str, &YoctoDownloadRequirement)],
    message: &'static str,
) {
    for (pn, _) in needs {
        // Diagnostics derive from validated output and use no worker-provided text.
        if failures.len() < MAX_FETCH_FAILURES
            && super::recipe_name(pn)
            && !failures.contains_key(*pn)
        {
            failures.insert((*pn).to_owned(), message.to_owned());
        }
    }
}
