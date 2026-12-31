use std::{
    fs, io,
    os::unix::fs::MetadataExt as _,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use rustix::{
    fs::{CWD, Mode, OFlags, ResolveFlags, openat2},
    io::Errno,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _},
    sync::watch,
    time::{self, MissedTickBehavior},
};
use ubs_proto::worker::v1::{CancelMode, JobOutcome, ResourceTelemetry};

use super::{Run, RunResult};
use crate::{cgroup::JobCgroup, slot::DrainCause, yocto::workspace};

const DISK_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn open_log(spec: &Run<'_>) -> Result<(fs::File, u64)> {
    let log = fs::File::from(
        openat2(
            CWD,
            spec.root.join(".build.log"),
            OFlags::WRONLY | OFlags::APPEND | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .context("opening the private Yocto build log")?,
    );
    let metadata = log.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "Yocto build log must be a private regular file"
    );
    Ok((log, spec.log_limit.saturating_sub(metadata.len())))
}

pub(super) async fn stream_log(
    mut pipe: impl AsyncRead + Unpin,
    file: fs::File,
    mut limit: u64,
) -> io::Result<()> {
    let mut file = tokio::fs::File::from_std(file);
    let mut buffer = [0; 16 * 1024];
    loop {
        let count = pipe.read(&mut buffer).await?;
        if count == 0 {
            return file.flush().await;
        }
        let write = count.min(usize::try_from(limit).unwrap_or(usize::MAX));
        if write != 0 {
            file.write_all(&buffer[..write]).await?;
            file.flush().await?;
            limit -= write as u64;
        }
    }
}

pub(super) async fn cancelled(stop: &mut watch::Receiver<CancelMode>) -> CancelMode {
    loop {
        let mode = *stop.borrow();
        if mode != CancelMode::Unspecified {
            return mode;
        }
        if stop.changed().await.is_err() {
            return CancelMode::Discard;
        }
    }
}

pub(super) async fn monitor_disk(
    spec: &Run<'_>,
    disk_limit: u64,
    stats: &mut ResourceTelemetry,
) -> Result<End> {
    let mut ticks = time::interval(DISK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut scan: Option<DiskScan> = None;
    stats.sample_interval_ms = Some(DISK_INTERVAL.as_millis() as u32);
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                if !workspace::reserve_available(spec.workspace, spec.reserve_bytes, spec.reserve_inodes)? {
                    return Ok(End::HostReserve);
                }
                if scan.is_none() {
                    scan = Some(DiskScan::start(spec.workspace));
                }
            }
            bytes = async {
                match scan.as_mut() {
                    Some(scan) => (&mut scan.task).await,
                    None => std::future::pending().await,
                }
            } => {
                scan = None;
                if let Some(limit) = sample_result(bytes?, disk_limit, stats)? {
                    return Ok(limit);
                }
            }
        }
    }
}

struct DiskScan {
    task: tokio::task::JoinHandle<Result<u64>>,
    cancel: Arc<AtomicBool>,
}

impl DiskScan {
    fn start(root: &Path) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let root = root.to_owned();
        let task = tokio::task::spawn_blocking(move || workspace::usage_until(&root, &flag));
        Self { task, cancel }
    }
}

impl Drop for DiskScan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn sample_result(
    result: Result<u64>,
    disk_limit: u64,
    stats: &mut ResourceTelemetry,
) -> Result<Option<End>> {
    let bytes = match result {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.downcast_ref::<Errno>().copied(),
                Some(Errno::ACCESS | Errno::OVERFLOW)
            ) =>
        {
            // Runner-controlled permissions or directory depth prevent reliable
            // accounting. Fail this build, but do not drain a healthy host.
            return Ok(Some(End::UnaccountableWorkspace));
        }
        Err(error) => return Err(error),
    };
    stats.disk_peak_bytes = stats.disk_peak_bytes.max(Some(bytes));
    stats.sample_count = Some(stats.sample_count.unwrap_or_default().saturating_add(1));
    Ok((bytes > disk_limit).then_some(End::DiskLimit))
}

pub(super) fn control_stat(group: &JobCgroup, file: &str, field: &str) -> Option<u64> {
    fs::read_to_string(group.path().join(file))
        .ok()?
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            (key == field).then_some(value)?.parse().ok()
        })
}

pub(super) enum End {
    Guest(u8, Vec<u8>),
    InvalidGuestResult,
    Cancelled(CancelMode),
    Timeout,
    DiskLimit,
    UnaccountableWorkspace,
    HostReserve,
}

pub(super) fn finish(end: End, mut telemetry: ResourceTelemetry) -> RunResult {
    let cancelled = matches!(end, End::Cancelled(_));
    let (outcome, stdout, drain) = match end {
        End::Guest(0, stdout) => (JobOutcome::Succeeded, stdout, None),
        End::Guest(_, stdout) => (JobOutcome::Failed, stdout, None),
        End::Cancelled(CancelMode::Kill)
        | End::Timeout
        | End::InvalidGuestResult
        | End::UnaccountableWorkspace => (JobOutcome::Failed, Vec::new(), None),
        End::Cancelled(mode) => (
            JobOutcome::Badhost,
            Vec::new(),
            Some(DrainCause::with_error(
                "yocto_cancelled",
                anyhow::anyhow!("Yocto backend cancelled with {mode:?}"),
            )),
        ),
        End::DiskLimit => {
            telemetry.disk_evictions = Some(1);
            (JobOutcome::Failed, Vec::new(), None)
        }
        End::HostReserve => {
            telemetry.disk_evictions = Some(1);
            (
                JobOutcome::Badhost,
                Vec::new(),
                Some(DrainCause::new("yocto_host_reserve")),
            )
        }
    };
    RunResult {
        outcome,
        stdout,
        telemetry,
        cancelled,
        drain,
    }
}
