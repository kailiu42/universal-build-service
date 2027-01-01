//! Qualification and attached execution of the fixed offline Yocto runner.

use std::{
    fs::{self, File},
    io,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use rustix::fs::{Mode, OFlags, open};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _},
    process::{ChildStderr, ChildStdin, ChildStdout},
    sync::watch,
    time::{self, Instant, MissedTickBehavior},
};
use ubs_builder::{core::Budget, driver::ReapError};
use ubs_proto::worker::v1::{CancelMode, JobOutcome, ResourceGrant, ResourceTelemetry};

use super::{
    kvm::RunResult,
    podman::{Podman, YoctoAttached, YoctoMount},
};
use crate::{slot::DrainCause, yocto::workspace};

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_DISK_BYTES: u64 = 16 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(100);

// This runs through the same isolation and mount setup as a build. Neither
// credentials nor task data are used during qualification.
pub(super) const PROBE: &str = r#"
import os
import shutil
import socket
import sys
from pathlib import Path
sys.path.insert(0, '/opt/ubs/runner')
from session import check_workspace, relay_address
assert os.getuid() == os.getgid() == 1000
assert Path('/opt/ubs/release').read_text().strip() == sys.stdin.read()
assert Path('/opt/ubs/runner/main.py').is_file()
assert shutil.which('socat')
assert {name for _, name in socket.if_nameindex()} == {'lo'}
with socket.socket() as loopback:
    loopback.bind(('127.0.0.1', 0))
check_workspace(Path('/ubs/work'), podman=True)
for path in ('/', '/ubs/bitbake', '/ubs/bitbake/source', '/ubs/layers/probe',
             '/ubs/downloads', '/ubs/sockets'):
    assert os.statvfs(path).f_flag & os.ST_RDONLY, path
for path in ('/ubs/work', '/tmp'):
    with os.fdopen(os.open(Path(path) / 'probe', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600),
                   'w') as output:
        output.write('ubs')
live = Path('/ubs/work/live')
live.write_text('ubs')
assert live.stat().st_mode & 0o004
address = relay_address('sstate', {'unix': 'sstate.sock'})
with socket.socket(socket.AF_UNIX) as relay:
    relay.settimeout(5)
    relay.connect(address.removeprefix('UNIX-CONNECT:'))
    assert relay.recv(1) == b'1'
print('ubs-yocto-ready')
"#;

pub(crate) struct PodmanYocto {
    digest: String,
    image_id: String,
}

impl PodmanYocto {
    pub(crate) async fn qualify(
        podman: &Podman,
        release: &str,
        reference: &str,
        digest: &str,
        bind_socket: impl FnOnce(&Path, &str) -> io::Result<tokio::net::UnixListener>,
    ) -> Result<Self> {
        let image_id = podman.inspect_yocto_image(reference, digest)?;
        let backend = Self {
            digest: digest.to_owned(),
            image_id,
        };
        let result = match backend.probe(podman, release, bind_socket).await {
            Err(error) if error.is::<ReapError>() => return Err(error),
            result => result,
        };
        // Podman only clears files after confirming container removal.
        podman.cleanup_slot(0)?;
        result?;
        Ok(backend)
    }

    async fn probe(
        &self,
        podman: &Podman,
        release: &str,
        bind_socket: impl FnOnce(&Path, &str) -> io::Result<tokio::net::UnixListener>,
    ) -> Result<()> {
        // Podman's startup has already recovered slot zero.
        let paths = Paths::create(podman.slot_root(0)?)?;
        let layer = paths.layer("probe");
        private_dir(&layer)?;
        let listener = bind_socket(&paths.sockets, "sstate.sock")?;
        fs::set_permissions(
            paths.sockets.join("sstate.sock"),
            fs::Permissions::from_mode(0o600),
        )?;
        let mut mounts = paths.mounts();
        mounts.push(YoctoMount::Layer {
            name: "probe",
            path: &layer,
        });
        let attached = podman.probe_yocto(
            0,
            &self.image_id,
            Budget {
                cpu_limit_millis: 1_000,
                memory_bytes: 256 * 1024 * 1024,
                disk_bytes: PROBE_DISK_BYTES,
                jobs: 1,
            },
            &mounts,
        )?;
        let (_keepalive, mut stop) = watch::channel(CancelMode::Unspecified);
        let transfer = async {
            let (mut stream, _) = listener.accept().await?;
            if fs::read(paths.work.join("live"))? != b"ubs" {
                return Err(io::Error::other(
                    "live Yocto workspace is not readable by the worker",
                ));
            }
            stream.write_all(b"1").await
        };
        let mut attached = attached;
        let (result, clean) = {
            let drive = drive(
                &mut attached,
                release.as_bytes(),
                None,
                &mut stop,
                PROBE_TIMEOUT,
                None,
            );
            tokio::pin!(drive, transfer);
            tokio::select! {
                result = &mut drive => result,
                result = &mut transfer => {
                    if let Err(error) = result {
                        (Err(error.into()), false)
                    } else {
                        drive.await
                    }
                }
            }
        };
        reap(attached, clean).await?;
        let End::Exited(status, Some(stdout)) = result? else {
            anyhow::bail!("Podman Yocto runtime probe did not produce a report");
        };
        ensure!(
            status.success() && stdout == b"ubs-yocto-ready\n",
            "Podman Yocto runtime probe failed"
        );
        let uid = rustix::process::geteuid().as_raw();
        ensure!(
            paths.work.symlink_metadata()?.uid() != uid,
            "Podman Yocto workspace still belongs to the worker before restoration"
        );
        podman.restore_yocto_output(0)?;
        let path = paths.work.join("probe");
        let metadata = path.symlink_metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.uid() == uid
                && metadata.permissions().mode() & 0o077 == 0
                && fs::read(path)? == b"ubs",
            "Podman did not restore a private Yocto workspace file to the worker"
        );
        Ok(())
    }

    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }

    pub(crate) fn budget(grant: &ResourceGrant, expected_disk_bytes: u64) -> Result<Budget> {
        let charged = grant
            .charged
            .as_ref()
            .context("missing Podman Yocto resource charge")?;
        ensure!(
            charged.disk_bytes == expected_disk_bytes
                && expected_disk_bytes > 0
                && charged.cpu_millis > 0
                && charged.cpu_millis <= grant.cpu_limit_millis
                && charged.memory_bytes > 0
                && (1..=255).contains(&grant.jobs),
            "invalid Podman Yocto grant or disk charge"
        );
        Ok(Budget {
            cpu_limit_millis: grant.cpu_limit_millis,
            memory_bytes: charged.memory_bytes,
            disk_bytes: expected_disk_bytes,
            jobs: grant.jobs,
        })
    }

    pub(crate) async fn run(&self, spec: Run<'_>) -> Result<RunResult> {
        let mut stop = spec.stop;
        if let Some(mode) = cancellation(&stop) {
            return Ok(finish(End::Cancelled(mode), Instant::now()));
        }
        let started = Instant::now();
        let log = match open_log(spec.root, spec.log_limit) {
            Ok(log) => log,
            Err(error) if space_exhausted(&error) => return Ok(finish(End::HostReserve, started)),
            Err(error) => return Err(error),
        };
        let image = self.image_id.clone();
        let paths = spec.paths.clone();
        let layers = spec.layers.to_vec();
        let podman = spec.podman;
        let launcher = podman.clone();
        let slot = spec.slot;
        let budget = spec.budget;
        let launch = tokio::task::spawn_blocking(move || {
            let layer_paths = layers
                .iter()
                .map(|name| paths.layer(name))
                .collect::<Vec<_>>();
            let mut mounts = paths.mounts();
            for (name, path) in layers.iter().zip(&layer_paths) {
                mounts.push(YoctoMount::Layer { name, path });
            }
            launcher.launch_yocto(slot, &image, budget, &mounts)
        })
        .await
        .map_err(|error| ReapError::new(error.into()))?;
        let mut attached = match launch {
            Err(error) if !error.is::<ReapError>() && space_exhausted(&error) => {
                return Ok(finish(End::HostReserve, started));
            }
            result => result?,
        };
        let (result, clean) = drive(
            &mut attached,
            spec.request,
            Some(log),
            &mut stop,
            spec.build_timeout.saturating_sub(started.elapsed()),
            Some(spec.reserve),
        )
        .await;
        reap(attached, clean).await?;
        let end = match cancellation(&stop) {
            Some(mode) => End::Cancelled(mode),
            None => match result {
                Err(error) if space_exhausted(&error) => End::HostReserve,
                result => result?,
            },
        };
        if matches!(&end, End::Exited(status, _) if matches!(status.code(), Some(125..=127))) {
            anyhow::bail!("Podman could not run the Yocto executor");
        }
        if matches!(&end, End::Exited(..) | End::Timeout) {
            // Restore after confirmed teardown, only when the worker will
            // consume output. Cleanup doesn't need to take ownership first.
            tokio::task::spawn_blocking(move || podman.restore_yocto_output(slot))
                .await
                .map_err(|error| ReapError::new(error.into()))??;
        }
        Ok(finish(
            cancellation(&stop).map_or(end, End::Cancelled),
            started,
        ))
    }
}

pub(crate) fn space_exhausted(error: &anyhow::Error) -> bool {
    use rustix::io::Errno;

    error.chain().any(|cause| {
        cause.downcast_ref::<Errno>() == Some(&Errno::NOSPC)
            || cause
                .downcast_ref::<io::Error>()
                .is_some_and(crate::resources::disk::exhausted)
    })
}

#[derive(Clone)]
pub(crate) struct Paths {
    pub(crate) work: PathBuf,
    input: PathBuf,
    pub(crate) bitbake: PathBuf,
    pub(crate) bitbake_source: PathBuf,
    pub(crate) downloads: PathBuf,
    layers: PathBuf,
    pub(crate) sockets: PathBuf,
    pub(crate) spool: PathBuf,
    tmp: PathBuf,
}

impl Paths {
    pub(crate) fn create(slot: &Path) -> Result<Self> {
        let input = slot.join("input/yocto");
        let bitbake = input.join("bitbake");
        let paths = Self {
            work: slot.join("root/yocto"),
            bitbake_source: bitbake.join("source"),
            bitbake,
            downloads: input.join("downloads"),
            layers: input.join("layers"),
            sockets: input.join("sockets"),
            spool: slot.join("tmp/yocto-relays"),
            tmp: slot.join("tmp/yocto"),
            input,
        };
        for path in [
            &paths.work,
            &paths.input,
            &paths.bitbake,
            &paths.bitbake_source,
            &paths.downloads,
            &paths.layers,
            &paths.sockets,
            &paths.spool,
            &paths.tmp,
        ] {
            private_dir(path)?;
        }
        // Only the daemon can traverse the enclosing slot (0700). Give its
        // confined sstate scanner read/search access after `:U` remaps this leaf.
        fs::set_permissions(&paths.work, fs::Permissions::from_mode(0o755))?;
        Ok(paths)
    }

    pub(crate) fn layer(&self, name: &str) -> PathBuf {
        self.layers.join(name)
    }

    fn mounts(&self) -> Vec<YoctoMount<'_>> {
        vec![
            YoctoMount::Downloads(&self.downloads),
            YoctoMount::Bitbake(&self.bitbake),
            YoctoMount::BitbakeSource(&self.bitbake_source),
            YoctoMount::Sockets(&self.sockets),
            YoctoMount::Work(&self.work),
            YoctoMount::Tmp(&self.tmp),
        ]
    }
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}

pub(crate) struct Run<'a> {
    pub(crate) podman: Arc<Podman>,
    pub(crate) slot: u32,
    pub(crate) root: &'a Path,
    pub(crate) paths: &'a Paths,
    pub(crate) layers: &'a [String],
    pub(crate) request: &'a [u8],
    pub(crate) budget: Budget,
    pub(crate) stop: watch::Receiver<CancelMode>,
    pub(crate) build_timeout: Duration,
    pub(crate) log_limit: u64,
    pub(crate) reserve: Reserve<'a>,
}

pub(crate) struct Reserve<'a> {
    pub(crate) root: &'a Path,
    pub(crate) bytes: u64,
    pub(crate) inodes: u64,
}

fn open_log(root: &Path, limit: u64) -> Result<(File, u64)> {
    let file = File::from(open(
        root.join(".build.log"),
        OFlags::WRONLY | OFlags::APPEND | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "unsafe Yocto log file"
    );
    Ok((file, limit.saturating_sub(metadata.len())))
}

enum End {
    Exited(ExitStatus, Option<Vec<u8>>),
    Cancelled(CancelMode),
    Timeout,
    HostReserve,
}

pub(crate) fn cancellation(stop: &watch::Receiver<CancelMode>) -> Option<CancelMode> {
    let mode = *stop.borrow();
    if mode != CancelMode::Unspecified {
        Some(mode)
    } else {
        stop.has_changed().err().map(|_| CancelMode::Discard)
    }
}

pub(crate) async fn cancelled(stop: &mut watch::Receiver<CancelMode>) -> CancelMode {
    loop {
        if let Some(mode) = cancellation(stop) {
            return mode;
        }
        if stop.changed().await.is_err() {
            return CancelMode::Discard;
        }
    }
}

async fn drive(
    attached: &mut YoctoAttached,
    request: &[u8],
    log: Option<(File, u64)>,
    stop: &mut watch::Receiver<CancelMode>,
    timeout: Duration,
    reserve: Option<Reserve<'_>>,
) -> (Result<End>, bool) {
    let transfer = async {
        let mut stdin =
            ChildStdin::from_std(attached.take_stdin().context("missing Podman stdin")?)?;
        let stdout =
            ChildStdout::from_std(attached.take_stdout().context("missing Podman stdout")?)?;
        let stderr =
            ChildStderr::from_std(attached.take_stderr().context("missing Podman stderr")?)?;
        let send = async move {
            // An executor may reject the request and close stdin before it exits.
            match stdin.write_all(request).await {
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                result => result,
            }
        };
        let wait = async {
            let mut ticks = time::interval(POLL_INTERVAL);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                if let Some(status) = attached.try_wait()? {
                    return Ok::<_, io::Error>(status);
                }
            }
        };
        let ((), stdout, (), status) =
            tokio::try_join!(send, read_report(stdout), copy_log(stderr, log), wait)?;
        Ok(End::Exited(status, stdout))
    };
    tokio::select! {
        biased;
        mode = cancelled(stop) => (Ok(End::Cancelled(mode)), false),
        () = time::sleep(timeout) => (Ok(End::Timeout), false),
        result = monitor_reserve(reserve) => (result, false),
        result = transfer => {
            let clean = matches!(&result, Ok(End::Exited(status, _)) if status.success());
            (result, clean)
        },
    }
}

async fn reap(attached: YoctoAttached, clean: bool) -> Result<()> {
    tokio::task::spawn_blocking(move || attached.reap(clean))
        .await
        .map_err(|error| ReapError::new(error.into()))?
}

async fn monitor_reserve(reserve: Option<Reserve<'_>>) -> Result<End> {
    let Some(reserve) = reserve else {
        return std::future::pending().await;
    };
    let mut ticks = time::interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        if !workspace::reserve_available(reserve.root, reserve.bytes, reserve.inodes)? {
            return Ok(End::HostReserve);
        }
    }
}

async fn read_report(mut stdout: impl AsyncRead + Unpin) -> io::Result<Option<Vec<u8>>> {
    let mut report = Vec::new();
    let truncated = (&mut stdout)
        .take((crate::yocto::MAX_REPORT_BYTES + 1) as u64)
        .read_to_end(&mut report)
        .await?
        > crate::yocto::MAX_REPORT_BYTES;
    if truncated {
        // Keep draining so an oversized report cannot stall attached reaping.
        tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
        return Ok(None);
    }
    Ok(Some(report))
}

async fn copy_log(mut stderr: impl AsyncRead + Unpin, log: Option<(File, u64)>) -> io::Result<()> {
    if let Some((file, limit)) = log {
        let mut file = tokio::fs::File::from_std(file);
        tokio::io::copy(&mut (&mut stderr).take(limit), &mut file).await?;
        file.flush().await?;
    }
    tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await?;
    Ok(())
}

fn finish(end: End, started: Instant) -> RunResult {
    let cancelled = matches!(end, End::Cancelled(_));
    let disk_evictions = matches!(end, End::HostReserve).then_some(1);
    let (outcome, stdout, drain) = match end {
        End::Exited(status, Some(stdout)) => {
            let outcome = if status.success() {
                JobOutcome::Succeeded
            } else {
                JobOutcome::Failed
            };
            (outcome, stdout, None)
        }
        End::Exited(_, None) | End::Timeout | End::Cancelled(CancelMode::Kill) => {
            (JobOutcome::Failed, Vec::new(), None)
        }
        End::Cancelled(mode) => (
            JobOutcome::Badhost,
            Vec::new(),
            Some(DrainCause::with_error(
                "yocto_cancelled",
                anyhow::anyhow!("Yocto backend cancelled with {mode:?}"),
            )),
        ),
        End::HostReserve => (
            JobOutcome::Badhost,
            Vec::new(),
            Some(DrainCause::new("yocto_host_reserve")),
        ),
    };
    RunResult {
        stdout,
        outcome,
        telemetry: ResourceTelemetry {
            main_wall_ms: u64::try_from(started.elapsed().as_millis()).ok(),
            disk_evictions,
            ..Default::default()
        },
        cancelled,
        drain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubs_proto::worker::v1::ResourceVector;

    #[test]
    fn budget_requires_the_exact_shared_disk_class() -> Result<()> {
        let mut grant = ResourceGrant {
            charged: Some(ResourceVector {
                disk_bytes: 100,
                cpu_millis: 500,
                memory_bytes: 1024,
            }),
            cpu_limit_millis: 1000,
            jobs: 1,
        };
        assert_eq!(PodmanYocto::budget(&grant, 100)?.disk_bytes, 100);
        for disk_bytes in [99, 101] {
            if let Some(charged) = &mut grant.charged {
                charged.disk_bytes = disk_bytes;
            }
            assert!(PodmanYocto::budget(&grant, 100).is_err());
        }
        Ok(())
    }

    #[test]
    fn disk_exhaustion_is_detected_through_io_context() {
        use rustix::io::Errno;

        let error = |errno: Errno| {
            anyhow::Error::from(io::Error::from_raw_os_error(errno.raw_os_error()))
                .context("copying Yocto data")
        };
        assert!(space_exhausted(&error(Errno::NOSPC)));
        assert!(space_exhausted(&Errno::NOSPC.into()));
        assert!(!space_exhausted(&error(Errno::ACCESS)));
    }

    #[tokio::test]
    async fn oversized_report_is_not_used_even_when_its_prefix_is_valid_json() -> Result<()> {
        let payload = b"{}";
        let report = read_report(&payload[..]).await?;
        assert_eq!(report.as_deref(), Some(payload.as_slice()));
        let mut oversized = payload.to_vec();
        oversized.resize(crate::yocto::MAX_REPORT_BYTES + 1, b' ');
        assert!(read_report(&oversized[..]).await?.is_none());
        Ok(())
    }
}
