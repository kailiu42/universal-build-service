//! Validate plan evidence against the frozen source snapshots and publish immutable artifacts.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::File,
    io::Write as _,
    os::fd::AsRawFd as _,
    path::{Path, PathBuf},
};

use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde::{Deserialize, Deserializer, de};
use sha2::{Digest as _, Sha256 as Hasher};
use ubs_model::{
    scm::CommitSha,
    types::{MultibuildName, ProjectName},
    yocto::{LayerPath, YoctoDirectCause, YoctoSchemaVersion},
};
use ubs_storage_client::{
    StorageClient,
    cache::{
        AttributionKind, CacheClass, CacheKey, CacheMetadata,
        attribution::{DiffArchiveLimits, read_archive},
    },
};
use ubs_yocto::plan::{LayerSnapshot, PlanContext, PlanLimits, parse_installed_graph, parse_plan};

use super::{
    ApiError, ContextInputs, Staged, Verified, cache_error, db_error, invalid_yocto_manifest,
    manifest_storage_error, tasks, unavailable,
};

const TARGET_BYTES: usize = 64 * 1024;
const ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
type Claims = BTreeMap<ProjectName, BTreeMap<LayerPath, bool>>;
type Membership = (
    BTreeMap<ProjectName, LayerSnapshot>,
    BTreeMap<ProjectName, BTreeSet<LayerPath>>,
);

pub(super) async fn verify(
    staged: &Staged<'_>,
    assignment: &tasks::Assignment,
    input: ContextInputs,
) -> Result<Verified, ApiError> {
    staged.only(&[
        "logfile",
        "result.json",
        "targets.json",
        "sigdata.tar",
        "diff.tar",
    ])?;
    let cache = staged.state.plan_cache.as_ref().ok_or_else(unavailable)?;
    let writer = &cache
        .prepare
        .as_ref()
        .ok_or_else(unavailable)?
        .artifact_writer;
    let storage = staged.state.scc_storage.get().ok_or_else(unavailable)?;
    let previous = if let Some(baseline) = &assignment.baseline {
        let mut conn = staged.state.db.pool().acquire().await.map_err(db_error)?;
        let context = tasks::context(&mut conn, baseline.context_id)
            .await
            .map_err(db_error)?
            .ok_or_else(super::fenced)?;
        if context.target != assignment.task.target {
            return Err(super::fenced());
        }
        let previous: ContextInputs = serde_json::from_value(context.inputs).map_err(db_error)?;
        if previous.domain_id != input.domain_id {
            return Err(super::fenced());
        }
        Some(previous)
    } else {
        None
    };
    let overrides = staged
        .optional("targets.json", TARGET_BYTES)
        .await?
        .map(|bytes| {
            serde_json::from_slice::<TargetReport>(&bytes)
                .map(|report| report.targets)
                .map_err(|_| invalid_yocto_manifest())
        })
        .transpose()?
        .unwrap_or_default();
    let limits = PlanLimits::default();
    let bytes = staged.read("result.json", limits.max_bytes).await?;
    let (bytes, claims, overrides) = tokio::task::spawn_blocking(move || {
        let graph = parse_installed_graph(&bytes, &limits).map_err(|_| invalid_yocto_manifest())?;
        if overrides.iter().any(|(target, unit)| {
            graph.output().skipped_targets.contains_key(target) || graph.unit(unit).is_none()
        }) {
            return Err(invalid_yocto_manifest());
        }
        Ok::<_, ApiError>((bytes, claims(&graph), overrides))
    })
    .await
    .map_err(manifest_storage_error)??;
    if overrides.len() > input.targets.len()
        || overrides
            .keys()
            .any(|target| !input.targets.contains(target))
    {
        return Err(invalid_yocto_manifest());
    }
    let (layers, removed_files) = membership(storage, &input, previous.as_ref(), claims).await?;
    let domain = input.domain_id;
    let context = PlanContext {
        layers,
        removed_files,
        resolved_autorev: input.revisions,
        targets: input.targets.into_iter().collect(),
        target_overrides: overrides,
        limits,
    };
    let sigdata = staged.optional("sigdata.tar", ARCHIVE_BYTES).await?;
    let diff = staged.optional("diff.tar", ARCHIVE_BYTES).await?;
    if diff.is_some()
        && assignment
            .baseline
            .as_ref()
            .and_then(|base| base.sigdata_sha256.as_ref())
            .is_none()
    {
        return Err(invalid_yocto_manifest());
    }
    let root = staged.state.root.clone();
    let (graph, plan, sigdata, diff, mut stats) = tokio::task::spawn_blocking(move || {
        let graph = parse_plan(&bytes, &context).map_err(|_| invalid_yocto_manifest())?;
        let sigdata = archive(&root, sigdata, AttributionKind::Sigdata)?;
        let diff = archive(&root, diff, AttributionKind::Diff)?;
        let plan = Artifact::compress(&root, &bytes)?;
        let stats = serde_json::json!({"target_overrides": context.target_overrides});
        Ok::<_, ApiError>((graph, plan, sigdata, diff, stats))
    })
    .await
    .map_err(manifest_storage_error)??;

    let digest = &plan.metadata.sha256;
    let key = CacheKey::new(domain, CacheClass::Plan, &format!("{digest}.json.zst"))
        .map_err(manifest_storage_error)?;
    cache
        .client
        .create_artifact(
            &key,
            &plan.metadata,
            writer,
            staged.capability,
            &plan.path(),
        )
        .await
        .map_err(cache_error)?;
    stats["context_id"] = assignment.context.id.into();
    if let Some(baseline) = &assignment.baseline {
        stats["previous_context_id"] = baseline.context_id.into();
    }
    for (kind, artifact, field) in [
        (AttributionKind::Sigdata, sigdata, "sigdata_sha256"),
        (AttributionKind::Diff, diff, "diff_sha256"),
    ] {
        if let Some(artifact) = artifact {
            let key = CacheKey::attribution(domain, digest, kind, &artifact.metadata.sha256)
                .map_err(manifest_storage_error)?;
            cache
                .client
                .create_artifact(
                    &key,
                    &artifact.metadata,
                    writer,
                    staged.capability,
                    &artifact.path(),
                )
                .await
                .map_err(cache_error)?;
            stats["attribution"][field] =
                serde_json::to_value(&artifact.metadata.sha256).map_err(manifest_storage_error)?;
        }
    }
    Ok(Verified::Plan {
        digest: plan.metadata.sha256,
        graph,
        stats,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetReport {
    #[serde(rename = "schema_version")]
    _version: YoctoSchemaVersion,
    #[serde(deserialize_with = "unique_bindings")]
    targets: BTreeMap<String, MultibuildName>,
}

fn unique_bindings<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, MultibuildName>, D::Error> {
    struct Visitor;
    impl<'de> de::Visitor<'de> for Visitor {
        type Value = BTreeMap<String, MultibuildName>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("distinct configured target names and their plan units")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut bindings = BTreeMap::new();
            while let Some((target, unit)) = map.next_entry()? {
                if bindings.insert(target, unit).is_some() {
                    return Err(de::Error::custom("duplicate target binding"));
                }
            }
            Ok(bindings)
        }
    }
    deserializer.deserialize_map(Visitor)
}

fn claims(graph: &ubs_yocto::plan::PlanGraph) -> Claims {
    let mut claims = Claims::new();
    for unit in &graph.output().units {
        claims
            .entry(unit.layer.clone())
            .or_default()
            .entry(unit.recipe_path.clone())
            .or_insert(false);
        for append in &unit.appends {
            claims
                .entry(append.layer.clone())
                .or_default()
                .entry(append.path.clone())
                .or_insert(false);
        }
        if let Some(reason) = &unit.reason {
            for cause in &reason.direct {
                if let YoctoDirectCause::File { layer, path } = cause {
                    claims
                        .entry(layer.clone())
                        .or_default()
                        .insert(path.clone(), true);
                }
            }
        }
    }
    claims
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Source<'a> {
    project: &'a ProjectName,
    snapshot_id: i64,
    commit: &'a CommitSha,
    root: Option<&'a str>,
}

fn sources(input: &ContextInputs) -> impl Iterator<Item = (&ProjectName, Source<'_>)> {
    let core = &input.core_snapshot;
    std::iter::once((
        input.core_project.as_ref().unwrap_or(&core.project),
        Source {
            project: &core.project,
            snapshot_id: core.snapshot_id,
            commit: &core.commit,
            root: Some("meta"),
        },
    ))
    .chain(input.layers.iter().map(|layer| {
        (
            &layer.project,
            Source {
                project: &layer.project,
                snapshot_id: layer.snapshot_id,
                commit: &layer.commit,
                root: layer.subdir.as_ref().map(LayerPath::as_str),
            },
        )
    }))
}

async fn membership(
    storage: &StorageClient,
    input: &ContextInputs,
    previous: Option<&ContextInputs>,
    mut claims: Claims,
) -> Result<Membership, ApiError> {
    let mut layers = BTreeMap::new();
    let mut removed = BTreeMap::new();
    for (name, source) in sources(input) {
        let mut regular_files = BTreeSet::new();
        if let Some(paths) = claims.remove(name) {
            let manifest = storage
                .get_layer_manifest(source.project, source.snapshot_id)
                .await
                .map_err(|_| unavailable())?;
            let mut absent = Vec::new();
            for (path, cause) in paths {
                if regular_file(&manifest, source, &path) {
                    regular_files.insert(path);
                } else if cause {
                    absent.push(path);
                }
            }
            drop(manifest);
            if !absent.is_empty()
                && let Some((_, prior)) =
                    previous.and_then(|input| sources(input).find(|(layer, _)| *layer == name))
                && source != prior
            {
                let manifest = storage
                    .get_layer_manifest(prior.project, prior.snapshot_id)
                    .await
                    .map_err(|_| unavailable())?;
                removed.insert(
                    name.clone(),
                    absent
                        .into_iter()
                        .filter(|path| regular_file(&manifest, prior, path))
                        .collect(),
                );
            }
        }
        layers.insert(
            name.clone(),
            LayerSnapshot {
                commit: source.commit.clone(),
                regular_files,
            },
        );
    }
    Ok((layers, removed))
}

fn regular_file(
    manifest: &ubs_storage_client::v1::layers::LayerManifest,
    source: Source<'_>,
    path: &LayerPath,
) -> bool {
    let path = path.as_str();
    source.root.is_none_or(|root| {
        path.strip_prefix(root)
            .is_some_and(|suffix| suffix.starts_with('/'))
    }) && manifest
        .entries
        .binary_search_by(|entry| entry.path.as_str().cmp(path))
        .is_ok_and(|index| manifest.entries[index].kind.blob().is_some())
}

struct Artifact {
    file: File,
    metadata: CacheMetadata,
}

impl Artifact {
    fn compress(root: &Path, bytes: &[u8]) -> Result<Self, ApiError> {
        let bytes = compress_to_vec(bytes, CompressionLevel::Fastest);
        let metadata = CacheMetadata {
            sha256: hex::encode(Hasher::digest(&bytes))
                .try_into()
                .map_err(manifest_storage_error)?,
            size: bytes.len() as u64,
        };
        let mut file = tempfile::tempfile_in(root).map_err(manifest_storage_error)?;
        file.write_all(&bytes).map_err(manifest_storage_error)?;
        Ok(Self { file, metadata })
    }

    fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }
}

fn archive(
    root: &Path,
    bytes: Option<Vec<u8>>,
    kind: AttributionKind,
) -> Result<Option<Artifact>, ApiError> {
    bytes
        .map(|bytes| {
            let limits = DiffArchiveLimits {
                max_entries: 16_384,
                max_file_bytes: if kind == AttributionKind::Diff {
                    1024 * 1024
                } else {
                    ARCHIVE_BYTES
                },
                max_archive_bytes: ARCHIVE_BYTES,
            };
            read_archive(bytes.as_slice(), kind, limits, |_, _, _, _| Ok(()))
                .map_err(|_| invalid_yocto_manifest())?;
            Artifact::compress(root, &bytes)
        })
        .transpose()
}
