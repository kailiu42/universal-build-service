//! Direct, per-attempt KVM boot of the pinned Yocto executor.

mod shares;
mod supervision;
mod tap;
mod vsock;

use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Read as _},
    os::{
        fd::AsRawFd as _,
        unix::fs::{FileTypeExt as _, MetadataExt as _},
    },
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::{
    process::Command,
    sync::watch,
    time::{self, Instant},
};
use ubs_builder::log_phase::Phase;
use ubs_proto::worker::v1::{CancelMode, JobOutcome, ResourceGrant, ResourceTelemetry};

use crate::{
    cgroup::JobCgroup,
    resources::MIB,
    slot::DrainCause,
    yocto::{Release, phase_log::PhaseLog, workspace},
};
use supervision::{End, cancelled, finish, monitor_disk, open_log, stream_log};

use super::{SourceNetwork, stage_network};

pub(crate) use vsock::Channels;

const QEMU: &str = "/usr/bin/qemu-system-x86_64";
const MKFS: &str = "/sbin/mke2fs";
const ALLOCATE: &str = "/usr/bin/fallocate";
const GUEST_MEMORY_MIN: u64 = 128 * MIB;
const GUEST_DISK_MIN: u64 = 128 * MIB;
const MANIFEST_LIMIT: u64 = 64 * 1024;
const SOURCE_NETWORK_VERSION: &str = "static-ipv4-v1";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MEMORY_OVERHEAD: u64 = 512 * MIB;

pub(crate) struct Mount {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub readonly: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Resolve,
    Plan,
    Fetch,
    Build,
}

impl Stage {
    pub(crate) const fn needs_source_network(self) -> bool {
        matches!(self, Self::Resolve | Self::Fetch)
    }

    pub(super) const fn report_limit(self) -> usize {
        match self {
            // Keep in sync with PlanLimits::default().max_bytes and guest/send-output.py.
            Self::Plan => 16 * 1024 * 1024,
            _ => crate::yocto::MAX_REPORT_BYTES,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Resolve => "resolve",
            Self::Plan => "plan",
            Self::Fetch => "fetch",
            Self::Build => "build",
        }
    }
}

pub(crate) struct Run<'a> {
    pub stage: Stage,
    pub network: Option<&'a SourceNetwork>,
    pub root: &'a Path,
    pub workspace: &'a Path,
    pub mounts: &'a [Mount],
    pub request: &'a [u8],
    pub grant: &'a ResourceGrant,
    pub group: &'a JobCgroup,
    pub build_timeout: Duration,
    pub kill_grace: Duration,
    pub reserve_bytes: u64,
    pub reserve_inodes: u64,
    pub log_limit: u64,
}

pub(crate) struct RunResult {
    pub stdout: Vec<u8>,
    pub outcome: JobOutcome,
    pub telemetry: ResourceTelemetry,
    pub cancelled: bool,
    pub drain: Option<DrainCause>,
}

#[derive(Debug, thiserror::Error)]
#[error("reaping Yocto VM processes")]
pub(crate) struct UnreapedProcess;

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    release: Release,
    platform: String,
    oci: Oci,
    guest: Guest,
}

#[derive(Deserialize)]
struct Oci {
    digest: String,
}

#[derive(Deserialize)]
struct Guest {
    source_network: Option<String>,
    kernel: Artifact,
    initramfs: Artifact,
    rootfs: Artifact,
}

#[derive(Deserialize)]
struct Artifact {
    file: String,
    sha256: String,
}

#[derive(Debug)]
pub(crate) struct Kvm {
    virtiofsd: PathBuf,
    digest: String,
    kernel: File,
    initramfs: File,
    rootfs: File,
    preparation: bool,
}

#[derive(Debug)]
pub(crate) struct Budget {
    cpus: u32,
    memory_mib: u64,
    disk_bytes: u64,
}

impl Budget {
    // Invert the 3/4 workspace split (before charging downloaded inputs).
    pub(crate) const DISK_MIN: u64 = GUEST_DISK_MIN.div_ceil(3) * 4;
    pub(crate) const DISK_MAX: u64 = i64::MAX as u64;

    pub(crate) fn from_grant(grant: &ResourceGrant) -> Result<Self> {
        let charged = grant
            .charged
            .as_ref()
            .context("missing KVM grant quantities")?;
        ensure!(
            (1..=255).contains(&grant.jobs)
                && grant.cpu_limit_millis > 0
                && charged.memory_bytes >= GUEST_MEMORY_MIN
                && charged.memory_bytes.is_multiple_of(MIB)
                && (Self::DISK_MIN..=Self::DISK_MAX).contains(&charged.disk_bytes),
            "Yocto grant cannot be fulfilled by a KVM guest"
        );
        Ok(Self {
            cpus: grant.jobs,
            memory_mib: charged.memory_bytes / MIB,
            disk_bytes: charged.disk_bytes,
        })
    }

    fn disk_split(&self, inputs: u64) -> Option<(u64, u64)> {
        let remaining = self.disk_bytes.checked_sub(inputs)?;
        // Reserve space in the same grant for host-side staging and for
        // filesystem metadata. Round the ext4 device down to whole MiB.
        let work = (remaining / 4 * 3 / MIB) * MIB;
        let output = (remaining - work).checked_sub(16 * MIB)?;
        (work >= GUEST_DISK_MIN).then_some((work, output))
    }
}

impl Kvm {
    pub(crate) async fn probe(virtiofsd: &Path) -> Result<()> {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "Yocto KVM requires an x86_64 host"
        );
        ensure!(
            !rustix::process::geteuid().is_root(),
            "Yocto KVM must run as an unprivileged user"
        );
        for path in ["/dev/kvm", "/dev/vhost-vsock"] {
            let device = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .with_context(|| format!("opening Yocto KVM device {path}"))?;
            ensure!(
                device.metadata()?.file_type().is_char_device(),
                "{path} is not a device"
            );
        }
        for (program, arg) in [(QEMU, "--version"), (MKFS, "-V"), (ALLOCATE, "--version")] {
            checked(command(program).arg(arg), program).await?;
        }
        let _channels = Channels::bind().context("probing host AF_VSOCK listeners")?;
        shares::probe(virtiofsd).await
    }

    pub(crate) fn load(
        manifest: &Path,
        digest: &str,
        release: Release,
        virtiofsd: PathBuf,
    ) -> Result<Self> {
        let mut bytes = Vec::new();
        trusted_file(manifest)?
            .take(MANIFEST_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MANIFEST_LIMIT,
            "oversized Yocto release manifest"
        );
        let spec: Manifest =
            serde_json::from_slice(&bytes).context("decoding Yocto release manifest")?;
        ensure!(
            spec.schema_version == 1
                && spec.platform == "linux/amd64"
                && spec.release == release
                && spec.oci.digest == digest,
            "Yocto guest manifest does not match the configured release and OCI digest"
        );
        let dir = manifest
            .parent()
            .context("missing guest bundle directory")?;
        Ok(Self {
            virtiofsd,
            digest: spec.oci.digest,
            kernel: verify(dir, &spec.guest.kernel)?,
            initramfs: verify(dir, &spec.guest.initramfs)?,
            rootfs: verify(dir, &spec.guest.rootfs)?,
            preparation: spec.guest.source_network.as_deref() == Some(SOURCE_NETWORK_VERSION),
        })
    }

    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }

    pub(crate) fn check_source_network(&self, network: &SourceNetwork) -> Result<()> {
        self.require_preparation_bundle()?;
        Self::source_attachment(network)?;
        Ok(())
    }

    fn require_preparation_bundle(&self) -> Result<()> {
        ensure!(
            self.preparation,
            "Yocto KVM requires a guest bundle with {SOURCE_NETWORK_VERSION} preparation support"
        );
        Ok(())
    }

    fn source_attachment(network: &SourceNetwork) -> Result<tap::Attachment> {
        let SourceNetwork::Kvm {
            tap,
            address,
            prefix,
            gateway,
            dns,
        } = network
        else {
            bail!("Yocto KVM requires a KVM source network")
        };
        network.validate()?;
        tap::Attachment::open(tap, *address, *prefix, *gateway, *dns)
    }

    pub(crate) async fn run(
        &self,
        spec: Run<'_>,
        channels: &Channels,
        mut stop: watch::Receiver<CancelMode>,
    ) -> Result<RunResult> {
        let network = stage_network(spec.stage, spec.network)?;
        if spec.stage != Stage::Build {
            self.require_preparation_bundle()?;
        }
        let budget = Budget::from_grant(spec.grant)?;
        let started = Instant::now();
        let host_oom_before = spec.group.oom_kills();
        let mut stats = ResourceTelemetry::default();
        let result = async {
            let readiness = PhaseLog::start(
                spec.root,
                spec.log_limit,
                Phase::ProviderPrepare,
                "kvm",
                "Prepare and start Yocto virtual machine",
            );
            let inputs = workspace::usage(spec.workspace)?;
            let Some((disk, output)) = budget.disk_split(inputs) else {
                return Ok(End::DiskLimit);
            };
            let drive = prepare_disk(&spec, disk).await?;
            let mut shares = shares::start(&spec, &self.virtiofsd).await?;
            let attachment = network.map(Self::source_attachment).transpose()?;
            let mut qemu = self.qemu(&spec, &budget, channels, drive.as_file(), attachment);
            shares.qemu_args(&mut qemu);
            let (serial_log, log_budget) = open_log(&spec)?;
            let (diagnostic_log, _) = open_log(&spec)?;
            let mut vm = qemu.spawn().context("starting Yocto QEMU")?;
            drop(qemu); // Only the child should own the attached TAP queue now.
            let serial = vm.stdout.take().context("missing QEMU serial console")?;
            let stderr = vm.stderr.take().context("missing QEMU stderr")?;
            let log_budget = log_budget.saturating_sub(readiness.finish(true));
            let diagnostics = (log_budget / 4).min(16 * 1024);
            let workspace = spec.workspace;
            let stage = spec.stage;
            let session = async move {
                let work = workspace.join("work");
                let wire = channels.serve(stage, workspace, &work, output);
                tokio::pin!(wire);
                let guest = tokio::select! {
                    biased;
                    result = &mut wire => result,
                    status = vm.wait() => {
                        ensure!(status?.success(), "QEMU exited abnormally before the guest result");
                        time::timeout(Duration::from_secs(2), &mut wire).await
                            .context("QEMU exited without a guest result")?
                    }
                    result = shares.exited() => {
                        // QEMU can close its virtiofs connection before its
                        // exit is visible to wait(). Preserve the exit reason.
                        let Ok(status) = time::timeout(Duration::from_secs(2), vm.wait()).await else {
                            result?;
                            bail!("Yocto virtiofsd stopped during a build");
                        };
                        ensure!(status?.success(), "QEMU exited abnormally before the guest result");
                        time::timeout(Duration::from_secs(2), &mut wire).await
                            .context("QEMU exited without a guest result")?
                    }
                };
                let guest = match guest {
                    Ok(guest) => guest,
                    Err(error)
                        if error.downcast_ref::<io::Error>().is_some_and(|error| {
                            matches!(
                                error.kind(),
                                io::ErrorKind::InvalidData
                                    | io::ErrorKind::UnexpectedEof
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::ConnectionReset
                            )
                        }) =>
                    {
                        return Ok(End::InvalidGuestResult);
                    }
                    Err(error) => return Err(error),
                };
                ensure!(
                    vm.wait().await?.success(),
                    "QEMU failed while shutting down"
                );
                Ok(End::Guest(guest.status, guest.stdout))
            };
            let (end, serial, stderr) = tokio::join!(
                session,
                stream_log(serial, serial_log, log_budget - diagnostics),
                stream_log(stderr, diagnostic_log, diagnostics),
            );
            serial?;
            stderr?;
            end
        };
        let end = tokio::select! {
            biased;
            mode = cancelled(&mut stop) => Ok(End::Cancelled(mode)),
            () = time::sleep_until(started + spec.build_timeout) => Ok(End::Timeout),
            result = result => result,
            result = monitor_disk(&spec, budget.disk_bytes, &mut stats) => result,
        };
        spec.group
            .reap(spec.kill_grace)
            .await
            .context(UnreapedProcess)?;
        stats.main_wall_ms = u64::try_from(started.elapsed().as_millis()).ok();
        // The Yocto guest protocol does not report guest memory or OOM
        // measurements. QEMU cgroup counters describe the host boundary only.
        let host_oom = host_oom_before
            .zip(spec.group.oom_kills())
            .is_some_and(|(before, after)| after > before);
        let end = match end {
            Err(_) if host_oom => End::InvalidGuestResult,
            Err(error) => End::HostFailure(error),
            Ok(end) => end,
        };
        Ok(finish(end, stats))
    }

    fn qemu(
        &self,
        spec: &Run<'_>,
        budget: &Budget,
        channels: &Channels,
        drive: &File,
        attachment: Option<tap::Attachment>,
    ) -> Command {
        let mut cmd = job_command(Path::new(QEMU), spec.group);
        let progress = if spec.stage == Stage::Build {
            format!(" ubs.progress={}", channels.progress_port())
        } else {
            String::new()
        };
        let network = attachment.map_or_else(String::new, |attachment| attachment.add_to(&mut cmd));
        let extra = spec
            .mounts
            .iter()
            .find_map(|mount| shares::extra_name(&mount.destination))
            .map_or_else(String::new, |name| format!(" ubs.share={name}"));
        cmd.current_dir(spec.workspace)
            .args([
                "-no-user-config", "-nodefaults", "-no-reboot", "-display", "none",
                "-monitor", "none", "-serial", "stdio", "-nic", "none",
                "-machine", "q35,memory-backend=mem", "-accel", "kvm", "-cpu", "host",
                "-sandbox", "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny",
                "-m", &format!("{}M", budget.memory_mib),
                "-object", &format!("memory-backend-memfd,id=mem,size={}M,share=on", budget.memory_mib),
                "-smp", &budget.cpus.to_string(),
                "-device", &format!("vhost-vsock-pci,guest-cid={}", channels.cid()),
            ])
            .arg("-kernel").arg(fd_path(&self.kernel))
            .arg("-initrd").arg(fd_path(&self.initramfs))
            .args(["-append", &format!(
                "root=/dev/vda rootfstype=ext4 ro init=/opt/ubs/guest/init console=ttyS0 quiet loglevel=4 panic=1 \
                net.ifnames=0 ipv6.disable=1 \
                ubs.mode={} ubs.share=layers ubs.share=bitbake ubs.share=downloads ubs.share=sstate-mirror \
                ubs.output={}{progress}{network}{extra}",
                spec.stage.name(), channels.output_port(),
            )])
            .stdout(Stdio::piped()).stderr(Stdio::piped());
        block(&mut cmd, "rootfs", &self.rootfs, true);
        block(&mut cmd, "workspace", drive, false);
        cmd
    }
}

fn trusted_file(path: &Path) -> Result<File> {
    let fd = openat2(
        CWD,
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .with_context(|| format!("opening Yocto release file {}", path.display()))?;
    let file = File::from(fd);
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.len() > 0
            && (meta.uid() == 0 || meta.uid() == rustix::process::geteuid().as_raw()),
        "Yocto release files must be nonempty regular files owned by root or the worker"
    );
    ensure!(
        meta.mode() & 0o022 == 0,
        "Yocto release files are writable by other users"
    );
    Ok(file)
}

fn verify(dir: &Path, artifact: &Artifact) -> Result<File> {
    let path = Path::new(&artifact.file);
    ensure!(
        artifact
            .file
            .as_bytes()
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
            && matches!(path.components().next(), Some(Component::Normal(_))),
        "invalid Yocto guest manifest filename"
    );
    let path = dir.join(path);
    let mut file = trusted_file(&path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let len = file.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        digest.update(&buffer[..len]);
    }
    ensure!(
        hex::encode(digest.finalize()) == artifact.sha256,
        "Yocto guest checksum mismatch: {}",
        path.display()
    );
    Ok(file)
}

fn fd_path(file: &File) -> String {
    // QEMU sees the verified inode even if the administrator replaces the
    // release directory while the worker is running. Never re-resolve it.
    format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd())
}

fn block(cmd: &mut Command, name: &str, file: &File, readonly: bool) {
    let block = serde_json::json!({
        "driver": "raw", "node-name": name, "read-only": readonly,
        "file": {
            "driver": "file", "filename": fd_path(file), "read-only": readonly,
            "cache": {"direct": true},
        },
    });
    cmd.args([
        "-blockdev",
        &block.to_string(),
        "-device",
        &format!("virtio-blk-pci,drive={name}"),
    ]);
}

async fn prepare_disk(spec: &Run<'_>, bytes: u64) -> Result<tempfile::NamedTempFile> {
    let seed = tempfile::tempdir_in(spec.workspace)?;
    tokio::fs::write(seed.path().join("request.json"), spec.request).await?;
    if matches!(spec.stage, Stage::Build | Stage::Plan) {
        match tokio::fs::copy(
            spec.workspace.join("work/cache-seed.json"),
            seed.path().join("cache-seed.json"),
        )
        .await
        {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("seeding the Yocto guest cache metadata"),
        }
    }
    // Drop the block device with the VM, before the common collector makes a
    // verified upload copy of its staged artifacts.
    let file = tempfile::NamedTempFile::new_in(spec.workspace)?;
    checked(
        job_command(Path::new(ALLOCATE), spec.group)
            .args(["-l", &bytes.to_string()])
            .arg(file.path()),
        "preallocating the Yocto job disk",
    )
    .await?;
    checked(
        job_command(Path::new(MKFS), spec.group)
            .args(["-q", "-F", "-t", "ext4", "-m", "0", "-E", "nodiscard", "-d"])
            .arg(seed.path())
            .arg(file.path()),
        "formatting the Yocto job disk",
    )
    .await?;
    Ok(file)
}

pub(super) fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

fn job_command(program: &Path, group: &JobCgroup) -> Command {
    // No QEMU or namespace helper code runs outside the attempt cgroup. The
    // parent check closes the race before setpriv installs PDEATHSIG.
    let mut cmd = command("/usr/bin/setpriv");
    cmd.args([
        "--pdeathsig",
        "KILL",
        "--no-new-privs",
        "--",
        "/bin/sh",
        "-eu",
        "-c",
        r#"[ "$PPID" = "$1" ]; printf '%s\n' "$$" >"$2/cgroup.procs"; shift 2; exec "$@""#,
        "ubs-yocto-kvm",
        &std::process::id().to_string(),
    ])
    .arg(group.path())
    .arg(program);
    cmd
}

async fn checked(cmd: &mut Command, operation: &str) -> Result<()> {
    let status = time::timeout(CONTROL_TIMEOUT, cmd.status())
        .await
        .with_context(|| format!("{operation} timed out"))?
        .with_context(|| operation.to_owned())?;
    ensure!(status.success(), "{operation} failed: {status}");
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_manifest(dir: &Path, release: &str, digest: &str) -> Result<PathBuf> {
    use std::fs;

    use serde_json::json;

    let artifact = |name: &str, bytes: &[u8]| -> Result<_> {
        fs::write(dir.join(name), bytes)?;
        Ok(json!({"file": name, "sha256": hex::encode(Sha256::digest(bytes))}))
    };
    let manifest = dir.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "schema_version": 1, "release": release, "platform": "linux/amd64",
            "oci": {"digest": digest},
            "guest": {
                "source_network": SOURCE_NETWORK_VERSION,
                "kernel": artifact("kernel", b"verified kernel")?,
                "initramfs": artifact("initrd", b"verified initramfs")?,
                "rootfs": artifact("rootfs", b"verified rootfs")?,
            },
        }))?,
    )?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::FileExt as _};

    use ubs_proto::worker::v1::ResourceVector;

    use super::*;

    #[test]
    fn refuses_mismatched_bundle_and_never_reopens_verified_files_by_name() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let digest = format!("sha256:{}", "a".repeat(64));
        let manifest = test_manifest(dir.path(), "scarthgap", &digest)?;
        let load = |release, digest| Kvm::load(&manifest, digest, release, PathBuf::new());
        assert!(load(Release::Scarthgap, "different digest").is_err());
        let backend = load(Release::Scarthgap, &digest)?;
        fs::rename(dir.path().join("kernel"), dir.path().join("old"))?;
        fs::write(dir.path().join("kernel"), b"replacement kernel")?;
        assert!(load(Release::Scarthgap, &digest).is_err());
        let mut bytes = [0; 15];
        backend.kernel.read_exact_at(&mut bytes, 0)?;
        assert_eq!(&bytes, b"verified kernel");
        Ok(())
    }

    #[test]
    fn older_guest_bundle_is_loadable_but_cannot_attach_a_source_network() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let digest = format!("sha256:{}", "a".repeat(64));
        let manifest = test_manifest(dir.path(), "scarthgap", &digest)?;
        let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&manifest)?)?;
        legacy["guest"]
            .as_object_mut()
            .context("test guest manifest")?
            .remove("source_network");
        fs::write(&manifest, serde_json::to_vec(&legacy)?)?;
        let backend = Kvm::load(&manifest, &digest, Release::Scarthgap, PathBuf::new())?;
        assert!(backend.require_preparation_bundle().is_err());
        Ok(())
    }

    #[test]
    fn minimum_whole_mib_grant_can_back_a_guest_disk() -> Result<()> {
        let grant = |disk_bytes| ResourceGrant {
            charged: Some(ResourceVector {
                cpu_millis: 1000,
                memory_bytes: 128 * MIB,
                disk_bytes,
            }),
            cpu_limit_millis: 1000,
            jobs: 1,
        };
        assert!(Budget::from_grant(&grant(170 * MIB)).is_err());
        let budget = Budget::from_grant(&grant(171 * MIB))?;
        assert_eq!(budget.disk_split(0), Some((128 * MIB, 27 * MIB)));
        assert!(Budget::from_grant(&grant(i64::MAX as u64)).is_ok());
        assert!(Budget::from_grant(&grant(i64::MAX as u64 + 1)).is_err());
        Ok(())
    }

    #[test]
    fn guest_and_staged_output_fit_in_the_grant_after_downloads() -> Result<()> {
        let mut grant = ResourceGrant {
            charged: Some(ResourceVector {
                cpu_millis: 2000,
                memory_bytes: 512 * MIB,
                disk_bytes: 1024 * MIB,
            }),
            cpu_limit_millis: 1500,
            jobs: 2,
        };
        let budget = Budget::from_grant(&grant)?;
        let inputs = 128 * MIB;
        let (work, stage) = budget
            .disk_split(inputs)
            .context("test budget cannot fit")?;
        assert!(work + stage + inputs < budget.disk_bytes);
        assert_eq!(budget.memory_mib, 512);
        assert_eq!(budget.cpus, 2);
        assert!(budget.disk_split(1024 * MIB).is_none());
        let fractional_memory = ResourceGrant {
            charged: grant.charged.map(|mut charged| {
                charged.memory_bytes += 1;
                charged
            }),
            ..grant
        };
        assert!(Budget::from_grant(&fractional_memory).is_err());
        grant.jobs = 256;
        assert!(Budget::from_grant(&grant).is_err());
        Ok(())
    }
}
