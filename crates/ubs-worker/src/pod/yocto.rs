use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, Permissions},
    future::Future,
    io::{self, Read as _, Write},
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use base64::{Engine as _, display::Base64Display, engine::general_purpose::STANDARD};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use prost::Message as _;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::watch;
use ubs_builder::log_phase::{Label, Phase as LogPhase};
use ubs_model::types::{MultibuildName, ProjectName};
use ubs_proto::{
    capability::CapabilityToken,
    dataplane::validate_result_name,
    worker::v1::{JobOutcome, ResultFile, YoctoBuildOutput, YoctoTask},
    yocto::validate_task_payload,
};
use ubs_storage_client::{
    layer_tree::{LayerCache, LayerCacheError},
    v1::{MAX_RESULT_FILES, layers::LayerEntryKind},
    worker::{
        CacheClient, CacheError, ConflictKind, DataPlaneError, WorkerDataPlane, WorkerLayerSource,
    },
};
use url::Url;

use super::{
    payload::{OUTPUT, bounded},
    storage::{self, Phase, PhaseError, Tickets, open_phase_file, restrict_phase_directory},
};
use crate::{
    inputs,
    yocto::{cache, results},
};

const JOB: &str = "/job/input.gz";
const BITBAKE: &str = "/ubs/bitbake";
const LAYERS: &str = "/ubs/layers";
const DOWNLOADS: &str = "/ubs/downloads";
const SSTATE: &str = "/ubs/sstate-mirror";
const WORK: &str = "/ubs/work";
const REPORT: &str = "ubs-result.json";
const RUNNER_PHASES: &str = "ubs-phases.log";
const FETCH_PHASES: &str = "ubs-fetch-phases.log";
// Match the runner's transcript limit. The archive also charges its overall log budget.
const MAX_PHASE_TRANSCRIPT_BYTES: usize = 4096;
const PHASE_BANNER: &str =
    "========================================================================";
const SEED: &str = "cache-seed.json";
const RESULT_PREFIX: &str = "UBS_YOCTO_RESULT_V1 ";
const MAX_JOB_GZIP_BYTES: usize = 768 * 1024;
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 32 * 1024 * 1024;
// Leave space below the default CRI container log rotation threshold.
const MAX_RESULT_GZIP_BYTES: usize = 6 * 1024 * 1024;
/// Upper bound on Yocto transfer container logs containing a complete manifest.
pub const MAX_YOCTO_MANIFEST_BYTES: usize =
    RESULT_PREFIX.len() + MAX_RESULT_GZIP_BYTES.div_ceil(3) * 4 + 1;

/// The frozen Yocto build and trusted transport configuration, without credentials.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YoctoPayload {
    /// Prost-encoded dispatcher `YoctoTask`.
    pub task: Vec<u8>,
    /// Credential-free JSON request for the offline runner.
    pub request: Vec<u8>,
    /// Allowed layer storage and result upload origins, set by the controller.
    pub trusted_origins: Vec<String>,
    /// Optional replacement PEM roots for layer and result storage.
    pub storage_ca: Option<String>,
    /// Configured cachestore HTTPS origin.
    pub cachestore_url: String,
    /// Optional replacement PEM roots for the cachestore.
    pub cachestore_ca: Option<String>,
    /// Writable build workspace grant in bytes.
    pub disk_bytes: u64,
    /// Aggregate verified input budget in bytes.
    pub input_bytes: u64,
    /// Artifact snapshot budget in bytes.
    pub output_bytes: u64,
    /// Maximum aggregate retained diagnostics in bytes.
    pub log_bytes: u64,
    /// Maximum retained bytes per unit diagnostic log.
    pub unit_log_bytes: u64,
    /// Maximum size of any sstate object staged for writeback.
    pub cache_object_bytes: u64,
    /// Dispatcher job ID.
    pub job_id: u64,
    /// Dispatcher attempt number.
    pub attempt: u32,
}

impl YoctoPayload {
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        self.validated_task()?;
        compress(self, MAX_JOB_GZIP_BYTES)
    }

    fn read() -> Result<(Self, YoctoTask)> {
        let bytes = bounded(File::open(JOB)?, MAX_JOB_GZIP_BYTES)?;
        let payload: Self = decompress(&bytes)?;
        let task = payload.validated_task()?;
        Ok((payload, task))
    }

    fn validated_task(&self) -> Result<YoctoTask> {
        ensure!(
            self.job_id != 0
                && self.attempt != 0
                && self.disk_bytes != 0
                && self.input_bytes != 0
                && self.output_bytes != 0
                && self.log_bytes != 0
                && self.unit_log_bytes != 0
                && self.cache_object_bytes != 0,
            "missing Yocto attempt identity or budget"
        );
        ensure!(
            !self.request.is_empty() && self.request.len() <= MAX_REQUEST_BYTES,
            "invalid Yocto request length"
        );
        ensure!(
            self.task.len() <= ubs_proto::MAX_MESSAGE_BYTES,
            "oversized Yocto task"
        );
        let task = YoctoTask::decode(self.task.as_slice())?;
        validate_task_payload(&task)?;
        for unit in &task.units {
            MultibuildName::try_from(unit.as_str())?;
        }
        Ok(task)
    }
}

/// Validated result file receipts and runner output, for the controller to publish.
#[derive(Debug, PartialEq)]
pub struct YoctoManifest {
    /// The protobuf `JobOutcome` value.
    pub outcome: i32,
    /// Result files staged to storage, without publication.
    pub files: Vec<ResultFile>,
    /// Prost-encoded `YoctoBuildOutput`.
    pub output: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireManifest {
    outcome: i32,
    files: Vec<WireFile>,
    output: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireFile {
    name: String,
    size: u64,
    sha256: String,
    md5: String,
}

impl YoctoManifest {
    /// Decode the single bounded manifest emitted by the trusted transfer phase.
    ///
    /// # Errors
    /// Returns an error for malformed framing or incomplete or mismatched receipts.
    pub fn parse_logs(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_YOCTO_MANIFEST_BYTES,
            "oversized Yocto transfer manifest"
        );
        let encoded = bytes
            .strip_prefix(RESULT_PREFIX.as_bytes())
            .context("missing Yocto transfer manifest")?;
        let encoded = encoded.strip_suffix(b"\n").unwrap_or(encoded);
        let compressed = STANDARD
            .decode(encoded)
            .context("invalid Yocto manifest framing")?;
        ensure!(
            compressed.len() <= MAX_RESULT_GZIP_BYTES,
            "oversized Yocto transfer manifest"
        );
        let wire: WireManifest = decompress(&compressed)?;
        let manifest = Self {
            outcome: wire.outcome,
            files: wire
                .files
                .into_iter()
                .map(|file| ResultFile {
                    name: file.name,
                    size: file.size,
                    sha256: file.sha256,
                    md5: file.md5,
                })
                .collect(),
            output: STANDARD.decode(wire.output)?,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    pub(crate) fn write_frame(self, mut writer: impl Write) -> Result<()> {
        self.validate()?;
        let wire = WireManifest {
            outcome: self.outcome,
            files: self
                .files
                .into_iter()
                .map(|file| WireFile {
                    name: file.name,
                    size: file.size,
                    sha256: file.sha256,
                    md5: file.md5,
                })
                .collect(),
            output: STANDARD.encode(self.output),
        };
        let compressed = compress(&wire, MAX_RESULT_GZIP_BYTES)?;
        writeln!(
            writer,
            "{RESULT_PREFIX}{}",
            Base64Display::new(&compressed, &STANDARD)
        )?;
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            matches!(
                JobOutcome::try_from(self.outcome)?,
                JobOutcome::Succeeded | JobOutcome::Failed
            ) && !self.output.is_empty()
                && self.output.len() <= results::MAX_REPORT_BYTES
                && self.files.len() <= MAX_RESULT_FILES,
            "invalid Yocto result envelope"
        );
        let output = YoctoBuildOutput::decode(self.output.as_slice())?;
        let mut files = BTreeMap::new();
        for file in &self.files {
            validate_result_name(&file.name)?;
            ensure!(
                lower_hex(&file.md5, 32)
                    && lower_hex(&file.sha256, 64)
                    && files.insert(file.name.as_str(), file).is_none(),
                "invalid Yocto result file receipt"
            );
        }
        ensure!(
            files.remove("logfile").is_some() && files.remove("meta").is_some_and(|f| f.size > 0),
            "missing Yocto logfile or log index receipt"
        );
        ensure!(
            output.artifacts.len() == files.len(),
            "incomplete Yocto artifact receipts"
        );
        for artifact in &output.artifacts {
            ensure!(
                files.remove(artifact.path.as_str()).is_some_and(
                    |file| file.size == artifact.size && file.sha256 == artifact.sha256
                ),
                "Yocto artifact receipt does not match the report"
            );
        }
        Ok(())
    }
}

fn lower_hex(digest: &str, len: usize) -> bool {
    digest.len() == len
        && digest
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

struct LimitWriter<W> {
    inner: W,
    remaining: usize,
}

impl<W: Write> Write for LimitWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.remaining {
            return Err(io::Error::other("Yocto payload exceeds byte limit"));
        }
        let written = self.inner.write(buf)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn compress(value: &impl Serialize, limit: usize) -> Result<Vec<u8>> {
    let mut writer = LimitWriter {
        inner: GzEncoder::new(
            LimitWriter {
                inner: Vec::new(),
                remaining: limit,
            },
            Compression::fast(),
        ),
        remaining: MAX_JSON_BYTES,
    };
    serde_json::to_writer(&mut writer, value)?;
    Ok(writer.inner.finish()?.inner)
}

fn decompress<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let json = bounded(MultiGzDecoder::new(bytes), MAX_JSON_BYTES)?;
    serde_json::from_slice(&json).context("invalid Yocto payload JSON")
}

fn cache_client(payload: &YoctoPayload) -> Result<CacheClient, PhaseError> {
    let create = || {
        let mut cache = CacheClient::builder(&payload.cachestore_url)?;
        if let Some(ca) = &payload.cachestore_ca {
            cache = cache.ca_pem(ca.as_bytes());
        }
        cache.build()
    };
    create().map_err(|_| PhaseError::Infrastructure("configuring Yocto cachestore client"))
}

fn data_plane_error(error: &anyhow::Error) -> Option<&DataPlaneError> {
    if let Some(CacheError::Transfer(error)) = error.downcast_ref::<CacheError>() {
        return Some(error);
    }
    if let Some(LayerCacheError::Download { source, .. }) = error.downcast_ref::<LayerCacheError>()
    {
        return source.get_ref()?.downcast_ref();
    }
    error.downcast_ref()
}

fn local_failure(error: &anyhow::Error) -> bool {
    error.is::<io::Error>()
        || error.is::<rustix::io::Errno>()
        || error.is::<tempfile::PersistError>()
        || matches!(
            error.downcast_ref::<LayerCacheError>(),
            Some(
                LayerCacheError::Io(_) | LayerCacheError::CrossDevice | LayerCacheError::LinkLimit
            )
        )
}

async fn with_ticket<T, F>(
    tickets: &mut Tickets,
    diagnostic: &'static str,
    mut operation: impl FnMut(watch::Receiver<CapabilityToken>) -> F,
) -> Result<T, PhaseError>
where
    F: Future<Output = Result<T>>,
{
    loop {
        let previous = tickets.cap.borrow().clone();
        match operation(tickets.cap.clone()).await {
            Ok(result) => return Ok(result),
            Err(error) => match data_plane_error(&error) {
                Some(DataPlaneError::Unauthorized) => tickets.renew(&previous).await?,
                Some(DataPlaneError::Conflict(ConflictKind::Fenced)) => {
                    return Err(PhaseError::Fenced);
                }
                Some(DataPlaneError::Io(error))
                    if error
                        .get_ref()
                        .is_some_and(|source| source.is::<cache::TransferLimit>()) =>
                {
                    return Err(PhaseError::InvalidJob(diagnostic));
                }
                Some(error) if inputs::classify(error) == Some(JobOutcome::Badhost) => {
                    return Err(PhaseError::Infrastructure(diagnostic));
                }
                _ if local_failure(&error) => return Err(PhaseError::Infrastructure(diagnostic)),
                _ => return Err(PhaseError::InvalidJob(diagnostic)),
            },
        }
    }
}

fn scratch() -> Result<tempfile::TempDir, PhaseError> {
    restrict_phase_directory(Path::new(OUTPUT))
        .and_then(|()| Ok(tempfile::tempdir_in(OUTPUT)?))
        .map_err(|_| PhaseError::Infrastructure("creating private Yocto scratch directory"))
}

fn debit(remaining: &mut u64, amount: u64) -> Result<()> {
    *remaining = remaining
        .checked_sub(amount)
        .context("Yocto input budget exhausted")?;
    Ok(())
}

fn read_only_tree(source: &Path, dest: &Path, remaining: &mut u64) -> Result<()> {
    fs::set_permissions(dest, Permissions::from_mode(0o755))?;
    for entry in source.read_dir()? {
        let entry = entry?;
        let source = entry.path();
        let dest = dest.join(entry.file_name());
        let metadata = source.symlink_metadata()?;
        if metadata.is_dir() {
            fs::create_dir(&dest)?;
            read_only_tree(&source, &dest, remaining)?;
        } else if metadata.is_symlink() {
            let target = source.read_link()?;
            debit(remaining, target.as_os_str().len() as u64)?;
            symlink(target, dest)?;
        } else {
            ensure!(metadata.is_file(), "unexpected Yocto input inode");
            debit(remaining, metadata.len())?;
            let mut target = File::create_new(dest)?;
            let bytes = io::copy(
                &mut File::open(source)?.take(metadata.len() + 1),
                &mut target,
            )?;
            ensure!(bytes == metadata.len(), "verified Yocto input size changed");
            target.set_permissions(Permissions::from_mode(
                metadata.permissions().mode() & 0o555,
            ))?;
        }
    }
    Ok(())
}

struct Snapshot<'a> {
    storage_url: &'a str,
    project: &'a str,
    id: i64,
    subdir: &'a str,
}

async fn snapshot(
    plane: &WorkerDataPlane,
    tickets: &mut Tickets,
    staging: &Path,
    snapshot: Snapshot<'_>,
    dest: &Path,
    remaining: &mut u64,
) -> Result<(), PhaseError> {
    let url = Url::parse(snapshot.storage_url)
        .map_err(|_| PhaseError::InvalidJob("invalid Yocto layer URL"))?;
    let project = ProjectName::try_from(snapshot.project)
        .map_err(|_| PhaseError::InvalidJob("invalid Yocto layer project"))?;
    let staging = tempfile::tempdir_in(staging)
        .map_err(|_| PhaseError::Infrastructure("creating Yocto snapshot scratch"))?;
    let cache = LayerCache::open(staging.path())
        .await
        .map_err(|_| PhaseError::Infrastructure("opening Yocto snapshot cache"))?;
    let cache = &cache;
    let url = &url;
    let project = &project;
    let limit = *remaining;
    let id = snapshot.id;
    // The scratch copy includes the complete pinned snapshot, even when only a
    // subdirectory will be made visible as the BitBake source.
    let tree = with_ticket(
        tickets,
        "fetching verified Yocto snapshot",
        |cap| async move {
            let manifest = plane.layer_manifest(url, project, id, &cap).await?;
            let mut budget = limit;
            for entry in &manifest.entries {
                let amount = match &entry.kind {
                    LayerEntryKind::Symlink { target } => target.len() as u64,
                    kind => kind.blob().map_or(0, |(_, size)| size),
                };
                debit(&mut budget, amount)?;
            }
            let source = WorkerLayerSource::new(plane, url, project, id, &cap, &manifest);
            Ok(cache.assemble(manifest, &source).await?)
        },
    )
    .await?;
    let src = if snapshot.subdir == "." {
        tree.path().to_owned()
    } else {
        tree.path().join(snapshot.subdir)
    };
    if !src.is_dir() || src.canonicalize().ok().as_ref() != Some(&src) {
        return Err(PhaseError::InvalidJob(
            "missing or unsafe Yocto snapshot subdirectory",
        ));
    }
    fs::create_dir(dest)
        .map_err(|_| PhaseError::Infrastructure("creating Yocto snapshot destination"))?;
    read_only_tree(&src, dest, remaining)
        .map_err(|_| PhaseError::Infrastructure("materializing verified Yocto snapshot"))?;
    drop(tree);
    staging
        .close()
        .map_err(|_| PhaseError::Infrastructure("removing Yocto snapshot scratch"))
}

fn write_read_only(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = File::create_new(dir.join(name))?;
    file.write_all(bytes)?;
    file.set_permissions(Permissions::from_mode(0o444))?;
    Ok(())
}

pub(super) async fn fetch() -> Result<(), PhaseError> {
    let (phase, mut record) =
        phase_label(LogPhase::InputsFetch, "Fetch and verify Yocto inputs").start();
    let (mut payload, task) = YoctoPayload::read()
        .map_err(|_| PhaseError::Infrastructure("reading projected Yocto job payload"))?;
    let client = cache_client(&payload)?;
    let plane = storage::data_plane(
        std::mem::take(&mut payload.trusted_origins),
        payload.storage_ca.as_deref(),
    )?;
    let mut tickets = Tickets::start(Phase::Fetch)
        .await
        .map_err(|_| PhaseError::Infrastructure("reading projected Yocto fetch ticket"))?;
    let temp = scratch()?;
    let staging = temp.path();
    let bitbake = Path::new(BITBAKE);
    let layers = Path::new(LAYERS);
    let mirror = Path::new(SSTATE);
    let context = task
        .execution
        .as_ref()
        .and_then(|execution| execution.bitbake.as_ref())
        .ok_or(PhaseError::InvalidJob("missing Yocto BitBake snapshot"))?;
    let mut remaining = payload.input_bytes;
    debit(
        &mut remaining,
        (payload.request.len() + context.commit.len()) as u64,
    )
    .map_err(|_| PhaseError::InvalidJob("Yocto request exceeds input budget"))?;
    for dir in [bitbake, layers] {
        fs::set_permissions(dir, Permissions::from_mode(0o755))
            .map_err(|_| PhaseError::Infrastructure("setting Yocto input directory permissions"))?;
    }
    snapshot(
        &plane,
        &mut tickets,
        staging,
        Snapshot {
            storage_url: &context.storage_url,
            project: &context.project,
            id: context.snapshot_id,
            subdir: &context.subdir,
        },
        &bitbake.join("source"),
        &mut remaining,
    )
    .await?;
    for layer in &task.layers {
        snapshot(
            &plane,
            &mut tickets,
            staging,
            Snapshot {
                storage_url: &layer.storage_url,
                project: &layer.project,
                id: layer.snapshot_id,
                subdir: ".",
            },
            &layers.join(&layer.mount),
            &mut remaining,
        )
        .await?;
    }
    let cache = &client;
    let task = &task;
    let download_limit = remaining;
    let downloads = with_ticket(
        &mut tickets,
        "staging pinned Yocto downloads",
        |cap| async move {
            let temp = tempfile::tempdir_in(staging)?;
            cache::downloads(
                cache,
                &cap,
                task,
                temp.path(),
                &temp.path().join("mirror"),
                download_limit,
            )
            .await?;
            Ok(temp)
        },
    )
    .await?;
    read_only_tree(
        &downloads.path().join("mirror"),
        Path::new(DOWNLOADS),
        &mut remaining,
    )
    .map_err(|_| PhaseError::Infrastructure("materializing verified Yocto downloads"))?;
    downloads
        .close()
        .map_err(|_| PhaseError::Infrastructure("removing Yocto download scratch"))?;

    restrict_phase_directory(mirror)
        .map_err(|_| PhaseError::Infrastructure("restricting Yocto sstate mirror directory"))?;
    let sstate_limit = remaining;
    with_ticket(
        &mut tickets,
        "preparing native Yocto cache inputs",
        |cap| async move {
            let result =
                cache::stage::prepare(cache, &cap, task, staging, mirror, sstate_limit).await;
            if result.as_ref().is_err_and(|error| {
                matches!(data_plane_error(error), Some(DataPlaneError::Unauthorized))
            }) {
                // An earlier lookup in this pass may have published mirror entries.
                for entry in mirror.read_dir()? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        fs::remove_dir_all(entry.path())?;
                    } else {
                        fs::remove_file(entry.path())?;
                    }
                }
            }
            result
        },
    )
    .await?;
    ensure_seed_fits_workspace(staging, payload.disk_bytes)?;
    fs::set_permissions(mirror, Permissions::from_mode(0o755))
        .map_err(|_| PhaseError::Infrastructure("publishing Yocto sstate mirror permissions"))?;
    let publish = || -> Result<()> {
        let mut source = File::open(staging.join(SEED))?;
        let mut seed = File::create_new(Path::new(WORK).join(SEED))?;
        io::copy(&mut source, &mut seed)?;
        seed.set_permissions(Permissions::from_mode(0o444))?;
        write_read_only(bitbake, "commit", context.commit.as_bytes())?;
        write_read_only(bitbake, "request.json", &payload.request)
    };
    publish().map_err(|_| PhaseError::Infrastructure("writing offline Yocto runner inputs"))?;
    temp.close()
        .map_err(|_| PhaseError::Infrastructure("removing Yocto fetch scratch"))?;
    record.push_str(&phase.finish(true, None, None));
    // Only fetch and transfer mount this volume, so build code cannot forge
    // the fetch transcript. Output publication does not depend on this note.
    let _ = write_read_only(Path::new(OUTPUT), FETCH_PHASES, record.as_bytes());
    Ok(())
}

fn ensure_seed_fits_workspace(staging: &Path, allowance: u64) -> Result<(), PhaseError> {
    let size = fs::metadata(staging.join(SEED))
        .map_err(|_| PhaseError::Infrastructure("checking Yocto native cache seed"))?
        .len();
    if size > allowance {
        return Err(PhaseError::InvalidJob(
            "Yocto cache seed exceeds work grant",
        ));
    }
    Ok(())
}

struct TransferResults {
    collected: results::Collected,
    diagnostics: [(&'static str, PathBuf); 2],
}

struct TransferLimits {
    unit_log_bytes: u64,
    log_bytes: u64,
    output_bytes: u64,
}

const fn phase_label(phase: LogPhase, message: &'static str) -> Label {
    Label {
        phase,
        source: "ubs-worker",
        format: "yocto",
        provider: Some("kubernetes"),
        command: None,
        message,
    }
}

fn append_phase_transcript(
    log: &mut File,
    root: &Path,
    name: &str,
    remaining: u64,
) -> io::Result<u64> {
    let limit = remaining.min(MAX_PHASE_TRANSCRIPT_BYTES as u64) as usize;
    if limit == 0 {
        return Ok(0);
    }
    let Ok(bytes) = open_phase_file(root, name).and_then(|file| bounded(file, limit)) else {
        return Ok(0);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(0);
    };
    // Generated metadata is ASCII. Reject arbitrary output, missing line
    // terminators and controls (including Unicode line and bidi controls).
    if !bytes
        .iter()
        .all(|&byte| byte == b'\n' || (b' '..=b'~').contains(&byte))
        || !text.ends_with('\n')
        || !text.lines().all(|line| {
            line.is_empty()
                || line == PHASE_BANNER
                || line.starts_with("[ubs-phase] event=start ")
                || line.starts_with("[ubs-phase] event=end ")
        })
    {
        return Ok(0);
    }
    log.write_all(&bytes)?;
    Ok(bytes.len() as u64)
}

async fn collect_transfer_results(
    task: &YoctoTask,
    work: &Path,
    fetch_output: &Path,
    staging: &Path,
    report: &[u8],
    limits: TransferLimits,
) -> Result<TransferResults, PhaseError> {
    let log = staging.join(".build.log");
    let mut archive_log = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&log)
        .map_err(|_| PhaseError::Infrastructure("opening private Yocto log staging"))?;
    let mut stage_prefix = || -> io::Result<()> {
        let fetch_bytes = append_phase_transcript(
            &mut archive_log,
            fetch_output,
            FETCH_PHASES,
            limits.log_bytes,
        )?;
        append_phase_transcript(
            &mut archive_log,
            work,
            RUNNER_PHASES,
            limits.log_bytes - fetch_bytes,
        )?;
        Ok(())
    };
    stage_prefix().map_err(|_| PhaseError::Infrastructure("staging Yocto phase logs"))?;

    let (stage_phase, start) = phase_label(
        LogPhase::ArtifactsCollect,
        "Verify and stage Yocto artifacts",
    )
    .start();
    let collected = results::collect(
        task,
        work,
        staging,
        report,
        limits.unit_log_bytes,
        limits.log_bytes,
        limits.output_bytes,
    )
    .await
    .map_err(|_| PhaseError::MalformedYoctoReport)?;
    let end = stage_phase.finish(true, None, None);
    let mut append_staging_phase = || -> io::Result<()> {
        // Append after indexed unit ranges; this records staging only, not an
        // upload or receipt that has yet to complete.
        let used = archive_log.metadata()?.len();
        if limits.log_bytes.saturating_sub(used) >= (start.len() + end.len()) as u64 {
            archive_log.write_all(start.as_bytes())?;
            archive_log.write_all(end.as_bytes())?;
        }
        Ok(())
    };
    append_staging_phase()
        .map_err(|_| PhaseError::Infrastructure("appending Yocto artifact staging phase"))?;
    Ok(TransferResults {
        collected,
        diagnostics: [("meta", staging.join(".build.meta")), ("logfile", log)],
    })
}

pub(super) async fn transfer() -> Result<(), PhaseError> {
    let (mut payload, task) = YoctoPayload::read()
        .map_err(|_| PhaseError::Infrastructure("reading projected Yocto job payload"))?;
    let work = Path::new(WORK);
    let report = open_phase_file(work, REPORT)
        .and_then(|file| bounded(file, results::MAX_REPORT_BYTES))
        .map_err(|_| PhaseError::MalformedYoctoReport)?;
    let temp = scratch()?;
    let staging = temp.path();
    let TransferResults {
        collected,
        diagnostics,
    } = collect_transfer_results(
        &task,
        work,
        Path::new(OUTPUT),
        staging,
        &report,
        TransferLimits {
            unit_log_bytes: payload.unit_log_bytes,
            log_bytes: payload.log_bytes,
            output_bytes: payload.output_bytes,
        },
    )
    .await?;
    drop(report);
    let client = cache_client(&payload)?;
    let plane = storage::data_plane(
        std::mem::take(&mut payload.trusted_origins),
        payload.storage_ca.as_deref(),
    )?;
    let mut tickets = Tickets::start(Phase::Transfer)
        .await
        .map_err(|_| PhaseError::Infrastructure("reading projected Yocto transfer ticket"))?;
    let task = &task;
    let cache = &client;
    let spool = staging.join("cache-upload");
    let spool = spool.as_path();
    let max_object = payload.cache_object_bytes.min(payload.disk_bytes);
    with_ticket(
        &mut tickets,
        "writing back Yocto sstate objects",
        |cap| async move { cache::writeback(cache, &cap, task, work, spool, max_object).await },
    )
    .await?;
    // The build has stopped and this container receives work read-only.
    // Check the fixed delta basename with the same confinement as the report.
    drop(
        open_phase_file(work, "cache-delta.json")
            .map_err(|_| PhaseError::InvalidJob("missing or unsafe Yocto cache delta"))?,
    );
    with_ticket(
        &mut tickets,
        "committing native Yocto cache mappings",
        |cap| async move { cache::stage::commit(cache, &cap, task, work).await },
    )
    .await?;
    let mut files = tickets
        .upload_files(
            &plane,
            collected
                .files
                .iter()
                .map(|(name, path)| (name.as_str(), path.as_path())),
        )
        .await?;
    // Stage the reserved logfile last, after work that could fail before a receipt.
    files.extend(
        tickets
            .upload_files(
                &plane,
                diagnostics
                    .iter()
                    .map(|(name, path)| (*name, path.as_path())),
            )
            .await?,
    );
    temp.close()
        .map_err(|_| PhaseError::Infrastructure("removing Yocto transfer scratch"))?;
    YoctoManifest {
        outcome: collected.outcome as i32,
        files,
        output: collected.output.encode_to_vec(),
    }
    .write_frame(io::stdout().lock())
    .map_err(|_| PhaseError::Infrastructure("emitting Yocto transfer manifest"))
}

#[cfg(test)]
mod tests {
    use md5::Md5;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use ubs_proto::worker::v1::YoctoBuildArtifact;

    use super::*;

    fn receipt(name: &str, bytes: &[u8]) -> ResultFile {
        ResultFile {
            name: name.into(),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
            md5: hex::encode(Md5::digest(bytes)),
        }
    }

    #[test]
    fn yocto_receipt_requires_one_complete_frame() -> Result<()> {
        let output = YoctoBuildOutput {
            schema_version: 1,
            ..Default::default()
        }
        .encode_to_vec();
        let mut frame = Vec::new();
        YoctoManifest {
            outcome: JobOutcome::Failed as i32,
            files: vec![
                receipt("logfile", b""),
                receipt("meta", br#"{"version":1,"logs":[]}"#),
            ],
            output: output.clone(),
        }
        .write_frame(&mut frame)?;
        assert_eq!(YoctoManifest::parse_logs(&frame)?.output, output);
        assert!(YoctoManifest::parse_logs(&frame[..frame.len() - 2]).is_err());
        let mut duplicated = frame.clone();
        duplicated.extend(frame);
        assert!(YoctoManifest::parse_logs(&duplicated).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn transfer_receipt_keeps_collected_unit_log_and_its_index_together() -> Result<()> {
        let work = tempfile::tempdir()?;
        let fetch_output = tempfile::tempdir()?;
        fs::create_dir(work.path().join("logs"))?;
        fs::create_dir(work.path().join("artifacts"))?;
        let artifact_name = "image.bin";
        let artifact = receipt(artifact_name, b"boot image");
        fs::write(
            work.path().join("artifacts").join(artifact_name),
            b"boot image",
        )?;
        fs::write(work.path().join("logs/image.log"), b"\xffboot-started\n")?;
        fs::write(work.path().join("logs/sdk.log"), b"sdk failed\n")?;
        let task = YoctoTask {
            units: vec!["image".into(), "sdk".into()],
            ..Default::default()
        };
        let report = serde_json::to_vec(&json!({
            "schema_version": 1,
            "units": [
                {"unit": "image", "status": {"code": "succeeded", "actual_signature": "a".repeat(64)}},
                {"unit": "sdk", "status": {"code": "failed", "details": "compile failed"}}
            ],
            "artifacts": [
                {"unit": "image", "path": artifact_name, "size": artifact.size, "sha256": &artifact.sha256}
            ]
        }))?;
        let completed_phase = |label: Label| {
            let (span, mut record) = label.start();
            record.push_str(&span.finish(true, None, None));
            record
        };
        let runner = completed_phase(Label {
            phase: LogPhase::PackageBuild,
            source: "bitbake",
            format: "yocto",
            provider: None,
            command: Some("bitbake -k --write-log"),
            message: "Build Yocto targets",
        });
        let fetch = completed_phase(phase_label(LogPhase::InputsFetch, "Fetch Yocto inputs"));
        for (runner, fetch, staging_notes) in [
            ("", "", false),
            (runner.as_str(), "", false),
            (runner.as_str(), fetch.as_str(), true),
        ] {
            if !runner.is_empty() {
                fs::write(work.path().join(RUNNER_PHASES), runner)?;
            }
            if !fetch.is_empty() {
                fs::write(fetch_output.path().join(FETCH_PHASES), fetch)?;
            }
            let staging = tempfile::tempdir()?;
            let prefix = format!("{fetch}{runner}");
            let log_bytes = if staging_notes {
                4096
            } else {
                prefix.len() + 9
            };
            let TransferResults {
                collected,
                diagnostics,
            } = collect_transfer_results(
                &task,
                work.path(),
                fetch_output.path(),
                staging.path(),
                &report,
                TransferLimits {
                    unit_log_bytes: 5,
                    log_bytes: log_bytes as u64,
                    output_bytes: artifact.size,
                },
            )
            .await?;
            let staged_artifact =
                receipt(artifact_name, &fs::read(&collected.files[artifact_name])?);
            let paths: BTreeMap<_, _> = diagnostics.into_iter().collect();
            let log = fs::read(&paths["logfile"])?;
            let meta = fs::read(&paths["meta"])?;
            let index: Value = serde_json::from_slice(&meta)?;
            let sdk: &[u8] = if staging_notes { b"sdk f" } else { b"sdk " };
            let offset = prefix.len();
            let sdk_offset = offset + 5;
            assert_eq!(
                index,
                json!({
                    "version": 1,
                    "logs": [
                        {"unit": "image", "offset": offset, "size": 5},
                        {"unit": "sdk", "offset": sdk_offset, "size": sdk.len()}
                    ]
                })
            );
            assert_eq!(&log[..offset], prefix.as_bytes());
            assert_eq!(&log[offset..sdk_offset], b"\xffboot");
            let (sdk_bytes, suffix) = log[sdk_offset..].split_at(sdk.len());
            assert_eq!(sdk_bytes, sdk);
            if staging_notes {
                let suffix = std::str::from_utf8(suffix)?;
                assert!(suffix.contains("[ubs-phase] event=start phase=artifacts_collect"));
                assert!(suffix.contains(
                    "[ubs-phase] event=end phase=artifacts_collect source=ubs-worker \
                     format=yocto provider=kubernetes status=ok duration_ms="
                ));
                assert!(log.len() <= log_bytes);
            } else {
                assert!(suffix.is_empty());
                assert_eq!(log.len(), log_bytes);
            }

            let mut manifest = YoctoManifest {
                outcome: collected.outcome as i32,
                files: vec![staged_artifact, receipt("logfile", &log)],
                output: collected.output.encode_to_vec(),
            };
            assert!(manifest.validate().is_err());
            manifest.files.push(receipt("meta", b""));
            assert!(manifest.validate().is_err());
            manifest.files[2] = receipt("meta", &meta);
            let mut frame = Vec::new();
            manifest.write_frame(&mut frame)?;
            let decoded = YoctoManifest::parse_logs(&frame)?;
            assert_eq!(
                decoded.files,
                [
                    artifact.clone(),
                    receipt("logfile", &log),
                    receipt("meta", &meta)
                ]
            );
        }
        Ok(())
    }

    #[test]
    fn archive_omits_unsafe_incomplete_or_over_budget_phase_transcripts() -> Result<()> {
        let work = tempfile::tempdir()?;
        let path = work.path().join(RUNNER_PHASES);
        let mut log = tempfile::tempfile()?;
        let limit = MAX_PHASE_TRANSCRIPT_BYTES as u64 * 2;
        for bytes in [
            &b"[ubs-phase] event=start phase=package_build \xff\n"[..],
            b"[ubs-phase] event=start phase=package_build \x1b\n",
            b"[ubs-phase] event=start phase=package_build \xe2\x80\xa8\n",
            b"[ubs-phase] event=start phase=package_build",
            b"unrelated tool output\n",
            &vec![b'\n'; MAX_PHASE_TRANSCRIPT_BYTES + 1],
        ] {
            fs::write(&path, bytes)?;
            assert_eq!(
                append_phase_transcript(&mut log, work.path(), RUNNER_PHASES, limit)?,
                0
            );
        }
        let (span, mut record) =
            phase_label(LogPhase::BuildrootInit, "Configure workspace").start();
        record.push_str(&span.finish(true, None, None));
        fs::write(&path, &record)?;
        assert_eq!(
            append_phase_transcript(
                &mut log,
                work.path(),
                RUNNER_PHASES,
                record.len() as u64 - 1,
            )?,
            0
        );
        let target = work.path().join("other");
        fs::rename(&path, &target)?;
        symlink(&target, &path)?;
        assert_eq!(
            append_phase_transcript(&mut log, work.path(), RUNNER_PHASES, limit)?,
            0
        );
        assert_eq!(log.metadata()?.len(), 0);
        Ok(())
    }

    #[test]
    fn yocto_receipt_rejects_digest_disagreement() -> Result<()> {
        let output = YoctoBuildOutput {
            schema_version: 1,
            artifacts: vec![YoctoBuildArtifact {
                path: "rpms/aarch64/demo.rpm".into(),
                size: 12,
                sha256: "a".repeat(64),
                ..Default::default()
            }],
            ..Default::default()
        };
        let wire = WireManifest {
            outcome: JobOutcome::Succeeded as i32,
            files: [
                ("logfile", 0),
                ("meta", 23),
                (output.artifacts[0].path.as_str(), 12),
            ]
            .into_iter()
            .map(|(name, size)| WireFile {
                name: name.into(),
                size,
                sha256: "b".repeat(64),
                md5: "c".repeat(32),
            })
            .collect(),
            output: STANDARD.encode(output.encode_to_vec()),
        };
        let invalid_frame = format!(
            "{RESULT_PREFIX}{}\n",
            STANDARD.encode(compress(&wire, MAX_RESULT_GZIP_BYTES)?),
        );
        assert!(YoctoManifest::parse_logs(invalid_frame.as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn yocto_input_copy_preserves_links_and_does_not_copy_unbudgeted_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source");
        let dest = dir.path().join("dest");
        fs::create_dir(&source)?;
        fs::create_dir(&dest)?;
        fs::write(source.join("tool"), b"script")?;
        fs::set_permissions(source.join("tool"), Permissions::from_mode(0o555))?;
        symlink("tool", source.join("entry"))?;
        let mut remaining = 10;
        read_only_tree(&source, &dest, &mut remaining)?;
        assert_eq!(remaining, 0);
        assert_eq!(fs::read_link(dest.join("entry"))?, Path::new("tool"));
        assert_eq!(
            fs::metadata(dest.join("tool"))?.permissions().mode() & 0o777,
            0o555
        );

        let small = dir.path().join("small");
        fs::create_dir(&small)?;
        assert!(read_only_tree(&source, &small, &mut 5).is_err());
        assert!(!small.join("tool").exists());
        Ok(())
    }
}
