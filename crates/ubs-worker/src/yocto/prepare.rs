use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufReader, Read as _},
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use rustix::{
    fd::OwnedFd,
    fs::{CWD, Dir, FileType, Mode, OFlags, ResolveFlags, fstat, open, openat2},
};
use serde::Serialize;
use ubs_model::{
    types::{MultibuildName, Sha256},
    yocto::{YoctoAppend, YoctoDownloadRequirement, YoctoFetchOutput, YoctoResolveOutput},
};
use ubs_proto::worker::v1::{
    JobOutcome, YoctoExecution, YoctoInputRef, YoctoPrepareTask, YoctoPreviousContext,
};
use ubs_storage_client::{
    cache::{
        AttributionKind, CacheClass, CacheKey,
        attribution::{
            ArchiveBudget, DiffArchiveLimits, PathEncoding, read_archive, task_name, unit_name,
        },
    },
    worker::CapabilitySource,
};

use super::{Completion, Host, Job, PhaseLog, Request, Stage, Workload, cache, executor, request};

const REPORT_LIMIT: u64 = 16 * 1024 * 1024;
const ARCHIVE_LIMIT: usize = 64 * 1024 * 1024;
const ARCHIVE_FILES: usize = 65_536;
const MAX_REQUEST: usize = 8 * 1024 * 1024;
const MAX_CREDENTIAL_BYTES: u64 = 256 * 1024;
const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);
const CONFINED: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_XDEV);

#[derive(Serialize)]
struct Fetch<'a> {
    #[serde(flatten)]
    base: Request<'a>,
    downloads: BTreeMap<String, Vec<YoctoDownloadRequirement>>,
}

#[derive(Serialize)]
struct Plan<'a> {
    #[serde(flatten)]
    base: Request<'a>,
    previous: Previous<'a>,
}

#[derive(Serialize)]
struct Previous<'a> {
    units: Vec<PreviousUnit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revisions: Option<&'a BTreeMap<String, String>>,
    layers: Vec<PreviousLayer<'a>>,
    sigdata: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Serialize)]
struct PreviousUnit {
    unit: MultibuildName,
    signature: Sha256,
    appends: Vec<YoctoAppend>,
    dependencies: Vec<MultibuildName>,
}

#[derive(Serialize)]
struct PreviousLayer<'a> {
    project: &'a str,
    commit: &'a str,
}

/// Copy only the selected attempt's credentials, without following links or
/// including the credential bytes in an error or the runner request.
pub(super) fn credentials(source: &Path, destination: &Path) -> Result<()> {
    let fd = openat2(
        CWD,
        source,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?;
    let mut source = File::from(fd);
    let metadata = source.metadata()?;
    let uid = rustix::process::geteuid().as_raw();
    ensure!(
        metadata.is_file()
            && (metadata.uid() == 0 || metadata.uid() == uid)
            && metadata.mode() & 0o077 == 0,
        "unsafe Yocto source credentials file"
    );
    fs::DirBuilder::new().mode(0o700).create(destination)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(destination.join("grants.json"))?;
    let size = io::copy(
        &mut (&mut source).take(MAX_CREDENTIAL_BYTES + 1),
        &mut output,
    )?;
    ensure!(
        size > 0 && size <= MAX_CREDENTIAL_BYTES,
        "invalid Yocto source credentials size"
    );
    Ok(())
}

pub(super) async fn encode(
    host: &Host,
    job: &Job,
    task: Workload<'_>,
    context: &YoctoExecution,
    jobs: u32,
    space: InputSpace<'_>,
) -> Result<Vec<u8>> {
    let base = request(task, context, jobs)?;
    let data = match (task, task.stage()?) {
        (Workload::Prepare(prepare), Stage::Fetch) => {
            let plan = prepare
                .fetch_plan
                .as_ref()
                .context("missing frozen fetch plan")?;
            let plan =
                cache::stage::read_plan(&host.cache, &job.cap, plan, &job.root, REPORT_LIMIT)
                    .await?;
            let mut downloads: BTreeMap<String, Vec<_>> = BTreeMap::new();
            for unit in plan.units {
                if unit.skip_reason.is_some() {
                    continue;
                }
                for need in unit.downloads {
                    let key = if need.filename.as_str().starts_with("uninative/") {
                        String::new()
                    } else {
                        unit.pn.clone()
                    };
                    let needs = downloads.entry(key).or_default();
                    if !needs.contains(&need) {
                        needs.push(need);
                    }
                }
            }
            serde_json::to_vec(&Fetch { base, downloads })?
        }
        (Workload::Prepare(prepare), Stage::Plan) if prepare.baseline_plan.is_some() => {
            let previous = stage_previous(host, job, prepare, context, space).await?;
            serde_json::to_vec(&Plan { base, previous })?
        }
        _ => serde_json::to_vec(&base)?,
    };
    ensure!(
        data.len() <= MAX_REQUEST,
        "Yocto preparation request is too large"
    );
    Ok(data)
}

pub(super) struct InputSpace<'a> {
    pub work: &'a Path,
    pub previous: &'a Path,
    pub mirror: &'a Path,
    pub available: u64,
}

async fn stage_previous<'a>(
    host: &Host,
    job: &Job,
    prepare: &'a YoctoPrepareTask,
    execution: &YoctoExecution,
    space: InputSpace<'_>,
) -> Result<Previous<'a>> {
    let plan = prepare
        .baseline_plan
        .as_ref()
        .context("missing frozen plan baseline")?;
    let plan =
        cache::stage::read_plan(&host.cache, &job.cap, plan, &job.root, REPORT_LIMIT).await?;
    let bytes = cache::stage::stage_lookup(
        &host.cache,
        &job.cap,
        &plan,
        cache::stage::StageInput {
            domains: &execution.domain_chain,
            ignore_sstate: &[],
            feed_enabled: false,
            work: space.work,
            mirror: space.mirror,
            max_bytes: space.available,
        },
    )
    .await?;
    let (revisions, layers) = match prepare.baseline_context.as_ref() {
        Some(YoctoPreviousContext { revisions, layers }) => (Some(revisions), layers.as_slice()),
        None => (None, &[][..]),
    };
    let sigdata = if let Some(input) = &prepare.baseline {
        previous_files(
            &host.cache,
            &job.cap,
            input,
            &job.root,
            space.previous,
            space.available - bytes,
        )
        .await?
    } else {
        BTreeMap::new()
    };
    Ok(Previous {
        units: plan
            .units
            .into_iter()
            .map(|unit| PreviousUnit {
                unit: unit.unit,
                signature: unit.signature,
                appends: unit.appends,
                dependencies: unit.dependencies,
            })
            .collect(),
        revisions,
        layers: layers
            .iter()
            .map(|layer| PreviousLayer {
                project: &layer.project,
                commit: &layer.commit,
            })
            .collect(),
        sigdata,
    })
}

async fn previous_files(
    client: &ubs_storage_client::worker::CacheClient,
    cap: &impl CapabilitySource,
    input: &YoctoInputRef,
    work: &Path,
    dir: &Path,
    available: u64,
) -> Result<BTreeMap<String, BTreeMap<String, String>>> {
    let key = CacheKey::new(input.domain, CacheClass::Attribution, &input.path)?;
    let digest = input.sha256.parse()?;
    let temp = tempfile::NamedTempFile::new_in(work)?;
    let archive_max = available.min(ARCHIVE_LIMIT as u64) as usize;
    cache::stage::read_object(client, cap, &key, &digest, &temp, archive_max as u64).await?;
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || {
        let decoder = ruzstd::decoding::StreamingDecoder::new_with_max_window_size(
            BufReader::new(temp.reopen()?),
            ARCHIVE_LIMIT as u64,
        )
        .map_err(|_| anyhow::anyhow!("invalid previous sigdata compression"))?;
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let mut paths = BTreeMap::<String, BTreeMap<String, String>>::new();
        read_archive(
            decoder,
            AttributionKind::Sigdata,
            archive_limits(archive_max),
            |unit, task, size, data| {
                let unit_dir = dir.join(unit);
                fs::create_dir_all(&unit_dir)?;
                let filename = format!("{task}.sigdata");
                let mut file = File::create_new(unit_dir.join(&filename))?;
                if io::copy(data, &mut file)? != size {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                }
                paths
                    .entry(unit.to_owned())
                    .or_default()
                    .insert(task.to_owned(), format!("/ubs/previous/{unit}/{filename}"));
                Ok(())
            },
        )?;
        Ok::<_, anyhow::Error>(paths)
    })
    .await?
}

pub(super) async fn collect(
    job: &Job,
    stage: Stage,
    work: &Path,
    report: Vec<u8>,
    mut completion: Completion,
    limit: u64,
    phase: Option<PhaseLog<'_>>,
) -> Completion {
    if completion.outcome != JobOutcome::Succeeded {
        return completion;
    }
    let work = work.to_owned();
    let dest = job.root.join("prepare-results");
    let result =
        tokio::task::spawn_blocking(move || stage_files(stage, &work, &dest, &report, limit)).await;
    if let Some(phase) = phase {
        phase.finish(matches!(&result, Ok(Ok(_))));
    }
    match result {
        Ok(Ok(files)) => completion.files = files,
        _ => {
            completion.outcome = JobOutcome::Failed;
            let _ = executor::note(&job.root, "invalid Yocto preparation result").await;
        }
    }
    completion
}

fn stage_files(
    stage: Stage,
    work: &Path,
    dest: &Path,
    report: &[u8],
    mut limit: u64,
) -> Result<BTreeMap<String, PathBuf>> {
    ensure!(
        stage != Stage::Build && !report.is_empty() && report.len() as u64 <= REPORT_LIMIT,
        "invalid Yocto preparation report"
    );
    reserve(&mut limit, report.len() as u64)?;
    fs::create_dir(dest)?;
    let report_name = if stage == Stage::Fetch {
        "downloads.json"
    } else {
        "result.json"
    };
    let report_path = dest.join(report_name);
    fs::write(&report_path, report)?;
    let mut outputs = BTreeMap::from([(report_name.to_owned(), report_path)]);
    match stage {
        Stage::Resolve => {
            let _: YoctoResolveOutput = serde_json::from_slice(report)?;
        }
        Stage::Plan => {
            let work_fd = open(work, DIR, Mode::empty())?;
            if let Some((file, size)) = regular(&work_fd, Path::new("targets.json"))? {
                ensure!(size <= 64 * 1024, "oversized Yocto target receipt");
                copy(file, size, &mut limit, &dest.join("targets.json"))?;
                outputs.insert("targets.json".to_owned(), dest.join("targets.json"));
            }
            for (kind, stem) in [
                (AttributionKind::Sigdata, "sigdata"),
                (AttributionKind::Diff, "diff"),
            ] {
                let name = format!("{stem}.tar");
                let path = dest.join(&name);
                if archive(&work_fd, kind, &path, &mut limit)? {
                    outputs.insert(name, path);
                }
            }
        }
        Stage::Fetch => {
            let report: YoctoFetchOutput = serde_json::from_slice(report)?;
            let work_fd = open(work, DIR, Mode::empty())?;
            for entry in report.downloads {
                let name = format!("download-{}", entry.sha256.as_str());
                if outputs.contains_key(&name) {
                    continue;
                }
                let path = Path::new("downloads").join(entry.filename.as_str());
                let (file, size) = regular(&work_fd, &path)?.context("missing fetched data")?;
                ensure!(size == entry.size, "fetched file changed size");
                let path = dest.join(&name);
                copy(file, size, &mut limit, &path)?;
                outputs.insert(name, path);
            }
        }
        Stage::Build => unreachable!("only preparation stages collect preparation receipts"),
    }
    Ok(outputs)
}

fn reserve(limit: &mut u64, size: u64) -> Result<()> {
    *limit = limit
        .checked_sub(size)
        .context("Yocto preparation exceeds disk budget")?;
    Ok(())
}

fn regular(root: &OwnedFd, path: &Path) -> Result<Option<(File, u64)>> {
    let fd = match openat2(
        root,
        path,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        CONFINED,
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = fstat(&fd)?;
    ensure!(
        FileType::from_raw_mode(metadata.st_mode).is_file() && metadata.st_nlink == 1,
        "invalid preparation file type"
    );
    use std::os::fd::AsRawFd as _;
    let readable = open(
        format!("/proc/self/fd/{}", fd.as_raw_fd()),
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(Some((
        File::from(readable),
        u64::try_from(metadata.st_size)?,
    )))
}

fn copy(file: File, size: u64, limit: &mut u64, output: &Path) -> Result<()> {
    reserve(limit, size)?;
    let mut output = File::create_new(output)?;
    ensure!(
        io::copy(&mut file.take(size), &mut output)? == size,
        "short preparation file"
    );
    Ok(())
}

fn archive(work: &OwnedFd, kind: AttributionKind, output: &Path, limit: &mut u64) -> Result<bool> {
    let root = match openat2(work, "tmp/ubs-sigdata", DIR, Mode::empty(), CONFINED) {
        Ok(dir) => Some(dir),
        Err(rustix::io::Errno::NOENT) => None,
        Err(error) => return Err(error.into()),
    };
    let limits = archive_limits((*limit).min(ARCHIVE_LIMIT as u64) as usize);
    let mut budget = ArchiveBudget::new(kind, limits)?;
    let mut builder = None;
    if kind == AttributionKind::Sigdata {
        builder = Some(tar::Builder::new(File::create_new(output)?));
    }
    if let Some(root) = root {
        for unit in names(&root, unit_name)? {
            let dir = openat2(&root, unit.as_str(), DIR, Mode::empty(), CONFINED)?;
            for name in names(&dir, |name| task_name(kind, name).is_some())? {
                let Some((file, size)) = regular(&dir, Path::new(&name))? else {
                    anyhow::bail!("missing plan archive entry");
                };
                let encoding = budget.reserve_entry(&unit, &name, size)?;
                if builder.is_none() {
                    builder = Some(tar::Builder::new(File::create_new(output)?));
                }
                let archive = builder.as_mut().context("open plan archive")?;
                let path = format!("{unit}/{name}");
                let mut header = tar::Header::new_ustar();
                if encoding == PathEncoding::GnuLongName {
                    let mut long = tar::Header::new_gnu();
                    let name = b"././@LongLink";
                    long.as_mut_bytes()[..name.len()].copy_from_slice(name);
                    long.set_entry_type(tar::EntryType::new(b'L'));
                    long.set_size((path.len() + 1) as u64);
                    long.set_cksum();
                    archive.append(&long, path.as_bytes().chain(&[0u8][..]))?;
                    header.set_path("sigdata-file")?;
                } else {
                    header.set_path(path)?;
                }
                header.set_mode(0o600);
                header.set_size(size);
                header.set_entry_type(tar::EntryType::Regular);
                header.set_cksum();
                let mut data = file.take(size);
                archive.append(&header, &mut data)?;
                ensure!(data.limit() == 0, "plan archive entry changed size");
            }
        }
    }
    if let Some(mut builder) = builder {
        builder.finish()?;
        reserve(limit, budget.bytes() as u64)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn archive_limits(max_archive_bytes: usize) -> DiffArchiveLimits {
    DiffArchiveLimits {
        max_archive_bytes,
        max_entries: ARCHIVE_FILES,
        max_file_bytes: ARCHIVE_LIMIT,
    }
}

fn names(dir: &OwnedFd, selected: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let mut output = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_str()?;
        if !matches!(name, "." | "..") && selected(name) {
            ensure!(
                output.len() < ARCHIVE_FILES,
                "too many plan archive entries"
            );
            output.push(name.to_owned());
        }
    }
    output.sort_unstable();
    Ok(output)
}

#[cfg(test)]
#[path = "prepare_tests.rs"]
mod tests;
