//! Trusted rootless OCI launcher. Workload code does not control Podman argv.

mod probe;
mod workspace;

use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead as _, BufReader, Read},
    net::Ipv4Addr,
    os::{
        fd::OwnedFd,
        unix::{
            fs::{FileTypeExt, MetadataExt},
            process::CommandExt as _,
        },
    },
    path::{Path, PathBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rustix::{
    io::Errno,
    process::{Pid, Signal, kill_process_group},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ubs_builder::{
    container::{ContainerConnection, ContainerLaunch},
    core::Budget,
    driver::ReapError,
};
use ubs_model::types::PackageFormat;

use super::{SourceNetwork, kvm::Stage, stage_network};
use crate::config::WorkerConfig;

const OWNER_LABEL: &str = "io.universalbuildservice.worker-owner";
const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const REAP_TIMEOUT: Duration = Duration::from_secs(8);
const START_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) struct Podman {
    inner: Arc<Inner>,
    package: HashMap<PackageFormat, (String, String)>,
}

struct Inner {
    workspace: workspace::Workspace,
    engine: probe::Engine,
    owner: String,
    userns_size: u32,
    // An occupied entry is either live or quarantined. Only a verified reap
    // clears it, including when the builder drops a connection without finish.
    occupied: Mutex<HashSet<u32>>,
    yocto_images: Mutex<HashSet<String>>,
}

pub(crate) fn slot_workspace_path(build_root: &Path, slot: u32) -> PathBuf {
    build_root.join("podman").join(slot.to_string())
}

impl Podman {
    pub(super) async fn open(config: &WorkerConfig, locked_root: &File) -> Result<Self> {
        let userns_size = config
            .podman()
            .context("missing Podman provider settings")?
            .userns_size;
        let build_root = config.build.root_dir.clone();
        let locked_root = locked_root.try_clone()?;
        let slots = config.worker.slots;
        let package = [
            PackageFormat::Rpm,
            PackageFormat::Deb,
            PackageFormat::Arch,
            PackageFormat::Apk,
        ]
        .into_iter()
        .filter_map(|format| {
            config
                .podman_package_image(format)
                .map(|image| (format, image.to_owned()))
        })
        .collect::<Vec<_>>();
        tokio::task::spawn_blocking(move || {
            let workspace = workspace::Workspace::open(build_root, locked_root, slots)?;
            let owner = format!(
                "ubs-{}",
                hex::encode(Sha256::digest(
                    workspace.root().as_os_str().as_encoded_bytes()
                ))
            );
            let engine = probe::Engine::open()?;
            let inner = Arc::new(Inner {
                workspace,
                engine,
                owner,
                userns_size,
                occupied: Mutex::new(HashSet::new()),
                yocto_images: Mutex::new(HashSet::new()),
            });
            inner.recover()?;
            for slot in 0..slots {
                inner.clear(slot)?;
            }
            inner.workspace.check(|_| false)?;
            let mut provider = Self {
                inner,
                package: HashMap::new(),
            };
            for (format, reference) in package {
                let id = match provider.inner.engine.resolve_image(&reference) {
                    Ok(image) => image.id,
                    Err(error) => {
                        tracing::warn!(
                            ?format,
                            error = %format!("{error:#}"),
                            "withholding failed Podman Package format"
                        );
                        continue;
                    }
                };
                provider.package.insert(format, (reference, id));
            }
            Ok(provider)
        })
        .await
        .context("join Podman host qualification")?
    }

    pub(super) fn offers_package(&self, format: PackageFormat) -> bool {
        self.package.contains_key(&format)
    }

    pub(crate) fn check_workspace(&self) -> Result<()> {
        // Keep the reservation state stable throughout the layout check.
        let occupied = self.inner.occupied()?;
        self.inner.workspace.check(|slot| occupied.contains(&slot))
    }

    pub(crate) fn slot_root(&self, slot: u32) -> Result<&Path> {
        if self.inner.occupied()?.contains(&slot) {
            return Err(ReapError::new(anyhow::anyhow!(
                "Podman slot {slot} is active or quarantined"
            ))
            .into());
        }
        self.inner.workspace.slot(slot)
    }

    pub(crate) fn cleanup_slot(&self, slot: u32) -> Result<()> {
        let result = (|| {
            self.inner.workspace.path(slot)?;
            self.inner.reserve(slot)?;
            self.inner.remove(&self.inner.name(slot), None)?;
            self.inner.clear(slot)?;
            self.inner.release(slot)
        })();
        result.map_err(|error| ReapError::new(error).into())
    }

    pub(crate) fn restore_yocto_output(&self, slot: u32) -> Result<()> {
        let restore = || -> Result<()> {
            self.inner.workspace.path(slot)?;
            self.inner.reserve(slot)?;
            require_absent(&self.inner.engine, &self.inner.name(slot))?;
            let work = self.inner.workspace.yocto_work(slot)?;
            // The OCI process is gone. In the rootless storage namespace 0:0
            // denotes the worker's host UID/GID. Walk only private work, not
            // staged inputs or shared objects, and never follow symlinks.
            probe::capture(
                self.inner
                    .find_in_storage_namespace()
                    .arg("-P")
                    .arg(&work)
                    .args([
                        "-xdev",
                        "-exec",
                        "/usr/bin/chown",
                        "-h",
                        "--",
                        "0:0",
                        "{}",
                        "+",
                    ]),
                "restore worker ownership of the stopped Yocto output tree",
            )?;
            let restored = fs::symlink_metadata(work)?;
            ensure!(
                restored.uid() == rustix::process::geteuid().as_raw()
                    && restored.gid() == rustix::process::getegid().as_raw(),
                "Yocto output ownership was not restored",
            );
            self.inner.release(slot)
        };
        restore().map_err(|error| ReapError::new(error).into())
    }

    pub(crate) fn launch_package(
        &self,
        slot: u32,
        image: &str,
        objects_path: &Path,
        launch: ContainerLaunch<'_>,
    ) -> Result<(ContainerConnection, Rc<OnceCell<String>>)> {
        let (_, id) = self
            .package
            .values()
            .find(|(reference, _)| reference == image)
            .context("package image has not been qualified by Podman")?;
        let workspace = self.slot_root(slot)?;
        check_objects(workspace, objects_path, launch.objects)?;
        let mut attached = self.start_package(PackageStart {
            slot,
            workspace,
            image: id,
            objects: objects_path,
            budget: launch.budget,
            setfcap: launch.setfcap,
            argv: &launch.args,
            deadline: launch.deadline,
        })?;
        let (Some(input), Some(output), Some(stderr)) = (
            attached.take_stdin(),
            attached.take_stdout(),
            attached.take_stderr(),
        ) else {
            attached.reap(false)?;
            bail!("Podman runner did not supply private pipes");
        };
        let reader = match thread::Builder::new().spawn(move || read_capacity_reason(stderr)) {
            Ok(reader) => reader,
            Err(error) => {
                attached.reap(false)?;
                return Err(error).context("start Podman runner stderr reader");
            }
        };
        let diagnosis = Rc::new(OnceCell::new());
        let reaped_diagnosis = Rc::clone(&diagnosis);
        let connection = ContainerConnection::new(
            File::from(OwnedFd::from(input)),
            File::from(OwnedFd::from(output)),
            move |clean| {
                // Reap first so the attach process cannot keep the pipe open.
                // If reap fails, do not wait on a potentially live boundary.
                attached.reap(clean)?;
                if let Ok(Ok(Some(reason))) = reader.join() {
                    let _ = reaped_diagnosis.set(reason);
                }
                Ok(())
            },
        );
        Ok((connection, diagnosis))
    }

    fn start_package(&self, start: PackageStart<'_>) -> Result<YoctoAttached> {
        let PackageStart {
            slot,
            workspace,
            image,
            objects,
            budget,
            setfcap,
            argv,
            deadline,
        } = start;
        let root = workspace.join("root");
        ensure!(
            fs::read_dir(&root)?.next().transpose()?.is_none(),
            "Package build root is not empty"
        );
        let mut command = self.inner.create(slot, budget, deadline, None)?;
        command
            .arg(format!("--userns=auto:size={}", self.inner.userns_size))
            .args([
                "--user=0:0",
                "--cap-add=CHOWN,DAC_OVERRIDE,FOWNER,KILL,SETGID,SETUID,SYS_CHROOT,SYS_ADMIN,SETPCAP",
                "--entrypoint=/usr/bin/sh",
            ]);
        if setfcap {
            command.arg("--cap-add=SETFCAP");
        }
        bind(
            &mut command,
            &root,
            "/buildroot",
            "rw,exec,nosuid,nodev,rprivate",
        )?;
        bind(
            &mut command,
            objects,
            "/objects",
            "ro,noexec,nosuid,nodev,rprivate",
        )?;
        command
            .args(["--", image, "-ec", ROOT_SETUP, "ubs-setup"])
            .args(argv);
        self.inner
            .start(slot, image, command, deadline, Stdio::piped())
    }

    pub(super) async fn resolve_yocto_image(&self, reference: &str) -> Result<(String, String)> {
        let inner = Arc::clone(&self.inner);
        let reference = reference.to_owned();
        tokio::task::spawn_blocking(move || {
            let image = inner.engine.resolve_image(&reference)?;
            inner
                .yocto_images
                .lock()
                .map_err(|_| anyhow::anyhow!("Podman image state poisoned"))?
                .insert(image.id.clone());
            Ok((image.id, image.manifest_digest))
        })
        .await
        .context("join Podman Yocto image resolution")?
    }

    pub(crate) fn check_source_network(&self, network: &SourceNetwork) -> Result<()> {
        self.inner
            .source_network(network, Instant::now() + START_TIMEOUT)?;
        Ok(())
    }

    pub(super) fn launch_yocto(
        &self,
        slot: u32,
        image: &str,
        budget: Budget,
        mounts: &[YoctoMount<'_>],
        stage: Stage,
        network: Option<&SourceNetwork>,
    ) -> Result<YoctoAttached> {
        ensure!(
            self.inner
                .yocto_images
                .lock()
                .map_err(|_| anyhow::anyhow!("Podman image state poisoned"))?
                .contains(image),
            "Yocto requires a verified immutable local image ID",
        );
        ensure!(
            self.inner.userns_size > 1000,
            "Yocto requires UID/GID 1000 in its user namespace"
        );
        let workspace = self.slot_root(slot)?;
        let deadline = Instant::now() + START_TIMEOUT;
        let source = stage_network(stage, network)?
            .map(|network| self.inner.source_network(network, deadline))
            .transpose()?;
        let mut command = self.inner.create(slot, budget, deadline, source.as_ref())?;
        command
            .arg(format!("--userns=auto:size={}", self.inner.userns_size))
            .args([
                "--user=1000:1000",
                "--entrypoint=/usr/bin/python3",
                &format!("--env=UBS_CPU_MILLIS={}", budget.cpu_limit_millis),
                &format!("--env=UBS_MEMORY_BYTES={}", budget.memory_bytes),
            ]);
        add_yocto_mounts(&mut command, workspace, stage, mounts)?;
        command.args(["--", image, "-E", "-B", "-c", YOCTO_GATE, stage.name()]);
        if let Some(source) = &source {
            command.arg(source.dns.to_string());
        }
        self.inner
            .start(slot, image, command, deadline, Stdio::piped())
    }
}

struct PackageStart<'a> {
    slot: u32,
    workspace: &'a Path,
    image: &'a str,
    objects: &'a Path,
    budget: Budget,
    setfcap: bool,
    argv: &'a [&'a str],
    deadline: Instant,
}

struct VerifiedNetwork {
    id: String,
    dns: Ipv4Addr,
}

impl VerifiedNetwork {
    fn args(command: &mut Command, source: Option<&Self>) {
        if let Some(source) = source {
            command.args([
                &format!("--network={}", source.id),
                &format!("--dns={}", source.dns),
                "--dns-search=.",
                "--dns-option=ndots:1",
            ]);
        } else {
            command.arg("--network=none");
        }
    }
}

fn shared_memory_args(command: &mut Command) {
    command.args([
        "--shm-size=16m",
        "--tmpfs=/dev/shm:rw,noexec,nosuid,nodev,size=16m,mode=1777",
    ]);
}

#[derive(Deserialize)]
struct InspectedNetwork {
    id: String,
    name: String,
    driver: String,
    internal: bool,
    dns_enabled: bool,
    ipv6_enabled: bool,
    subnets: Vec<Subnet>,
    #[serde(default)]
    options: HashMap<String, String>,
    #[serde(default)]
    ipam_options: HashMap<String, String>,
    #[serde(default)]
    network_dns_servers: Vec<Ipv4Addr>,
}

#[derive(Deserialize)]
struct Subnet {
    gateway: Ipv4Addr,
}

fn inspect_source_network(stdout: &[u8], name: &str, dns: Ipv4Addr) -> Result<VerifiedNetwork> {
    let [inspected]: [InspectedNetwork; 1] = serde_json::from_slice(stdout)
        .with_context(|| format!("decoding Podman source network {name}"))?;
    ensure!(
        inspected.name == name
            && hex_id(&inspected.id)
            && inspected.driver == "bridge"
            && !inspected.internal
            && !inspected.dns_enabled
            && !inspected.ipv6_enabled
            && inspected.network_dns_servers.is_empty()
            && inspected
                .ipam_options
                .get("driver")
                .is_none_or(|driver| driver != "none")
            && inspected
                .options
                .get("no_default_route")
                .is_none_or(|value| value == "false")
            && inspected
                .subnets
                .iter()
                .any(|subnet| super::unicast(subnet.gateway)),
        "Podman source network {name} must be a routable IPv4-only bridge with embedded DNS disabled"
    );
    Ok(VerifiedNetwork {
        id: inspected.id,
        dns,
    })
}

impl Inner {
    fn source_network(&self, source: &SourceNetwork, deadline: Instant) -> Result<VerifiedNetwork> {
        let SourceNetwork::Podman { network, dns } = source else {
            bail!("Yocto Podman requires a Podman source network")
        };
        source.validate()?;
        let output = probe::capture(
            self.engine
                .command_until(deadline)?
                .args(["network", "inspect", "--", network]),
            "inspect configured rootless Podman source network",
        )?;
        inspect_source_network(&output.stdout, network, *dns)
    }

    fn name(&self, slot: u32) -> String {
        format!("{}-{slot}", self.owner)
    }

    fn occupied(&self) -> Result<MutexGuard<'_, HashSet<u32>>> {
        self.occupied
            .lock()
            .map_err(|_| anyhow::anyhow!("Podman slot state poisoned"))
    }

    fn reserve(&self, slot: u32) -> Result<()> {
        ensure!(
            self.occupied()?.insert(slot),
            "Podman slot {slot} is active or quarantined"
        );
        Ok(())
    }

    fn release(&self, slot: u32) -> Result<()> {
        self.occupied()?.remove(&slot);
        Ok(())
    }

    fn create(
        &self,
        slot: u32,
        budget: Budget,
        deadline: Instant,
        source: Option<&VerifiedNetwork>,
    ) -> Result<Command> {
        let mut command = self.engine.command_until(deadline)?;
        command.args([
            "create",
            "--interactive",
            "--no-hosts",
            "--no-hostname",
            "--pull=never",
            "--pid=private",
            "--ipc=private",
            "--uts=private",
        ]);
        cgroup_args(&mut command, budget, self.engine.cgroup_parent())?;
        shared_memory_args(&mut command);
        command.args([
            "--http-proxy=false",
            "--unsetenv-all",
            "--env",
            &format!("PATH={PATH}"),
            "--security-opt=no-new-privileges",
            "--security-opt=label=disable",
            "--read-only",
            "--read-only-tmpfs=false",
            "--umask=0022",
            "--image-volume=ignore",
            "--workdir=/",
            "--systemd=false",
            "--init=false",
            "--no-healthcheck",
            "--restart=no",
            "--log-driver=none",
            "--sdnotify=ignore",
            "--cap-drop=ALL",
            "--name",
            &self.name(slot),
            "--label",
            &format!("{OWNER_LABEL}={}", self.owner),
        ]);
        VerifiedNetwork::args(&mut command, source);
        Ok(command)
    }

    fn start(
        self: &Arc<Self>,
        slot: u32,
        image: &str,
        mut create: Command,
        deadline: Instant,
        stderr: Stdio,
    ) -> Result<YoctoAttached> {
        ensure!(
            Instant::now() < deadline,
            "Podman startup deadline exceeded"
        );
        self.reserve(slot).map_err(ReapError::new)?;
        let mut attached = YoctoAttached {
            inner: Arc::clone(self),
            slot,
            child: None,
            id: None,
            status: None,
            cleanup_started: false,
        };
        let result = (|| {
            let name = self.name(slot);
            ensure!(
                !exists(self.engine.command_until(deadline)?, &name)?,
                "Podman container still exists: {name}"
            );
            ensure!(
                Instant::now() < deadline,
                "Podman startup deadline exceeded"
            );
            let output = probe::capture(&mut create, "create rootless Podman container")?;
            let id = std::str::from_utf8(&output.stdout)?.trim();
            ensure!(
                hex_id(id),
                "Podman create did not return a full container ID"
            );
            attached.id = Some(id.to_owned());
            let inspected = probe::capture(
                self.engine.command_until(deadline)?.args([
                    "container",
                    "inspect",
                    "--format={{.Image}}",
                    "--",
                    id,
                ]),
                "verify immutable Podman container image",
            )?;
            let actual = std::str::from_utf8(&inspected.stdout)?.trim();
            ensure!(
                actual.strip_prefix("sha256:").unwrap_or(actual)
                    == image.strip_prefix("sha256:").unwrap_or(image),
                "Podman container image changed after qualification"
            );
            ensure!(
                Instant::now() < deadline,
                "Podman startup deadline exceeded"
            );
            let child = self
                .engine
                .command(false)
                .args([
                    "start",
                    "--attach",
                    "--interactive",
                    "--sig-proxy=false",
                    "--detach-keys=",
                    "--",
                    id,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(stderr)
                .process_group(0)
                .spawn()
                .context("attach to rootless Podman container")?;
            attached.child = Some(child);
            Ok(())
        })();
        if let Err(error) = result {
            attached.reap(false)?;
            return Err(error);
        }
        Ok(attached)
    }

    fn recover(&self) -> Result<()> {
        let output = probe::capture(
            self.engine.command(true).args([
                "ps",
                "--all",
                "--filter",
                &format!("label={OWNER_LABEL}={}", self.owner),
                "--format={{.Names}}",
            ]),
            "list owned Podman containers",
        )?;
        for name in std::str::from_utf8(&output.stdout)?.lines() {
            let slot = name
                .strip_prefix(&self.owner)
                .and_then(|suffix| suffix.strip_prefix('-'))
                .and_then(|slot| slot.parse::<u32>().ok())
                .context("invalid owned Podman container name")?;
            ensure!(
                name == self.name(slot),
                "noncanonical owned Podman slot name"
            );
            self.remove(name, None)?;
        }
        Ok(())
    }

    fn remove(&self, name: &str, expected: Option<&str>) -> Result<()> {
        if !exists(self.engine.command(true), name)? {
            return expected.map_or(Ok(()), |id| require_absent(&self.engine, id));
        }
        let template = format!("{{{{.ID}}}} {{{{index .Config.Labels \"{OWNER_LABEL}\"}}}}");
        let owner = probe::capture(
            self.engine.command(true).args([
                "container",
                "inspect",
                "--format",
                &template,
                "--",
                name,
            ]),
            "confirm Podman container ownership",
        )?;
        let (id, label) = std::str::from_utf8(&owner.stdout)?
            .trim()
            .split_once(' ')
            .context("missing Podman container ownership")?;
        ensure!(
            hex_id(id) && label == self.owner && expected.is_none_or(|expected| id == expected),
            "refusing to remove unowned or replaced Podman container {name}"
        );
        probe::capture(
            self.engine
                .command(true)
                .args(["rm", "--force", "--time=0", "--", id]),
            "remove owned Podman container",
        )?;
        require_absent(&self.engine, id)?;
        require_absent(&self.engine, name)
    }

    fn clear(&self, slot: u32) -> Result<()> {
        self.workspace.reset(slot, self.find_in_storage_namespace())
    }

    fn find_in_storage_namespace(&self) -> Command {
        // The ordinary rootless storage namespace maps automatic subuids
        // which may own staged files, without granting host privileges.
        let mut command = self.engine.command_for(Duration::from_secs(30));
        command.args(["unshare", "/usr/bin/find"]);
        command
    }
}

fn exists(mut command: Command, name: &str) -> Result<bool> {
    let status = command
        .args(["container", "exists", "--", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("cannot verify Podman container state for {name}: {status}"),
    }
}

fn require_absent(engine: &probe::Engine, name: &str) -> Result<()> {
    ensure!(
        !exists(engine.command(true), name)?,
        "Podman container still exists: {name}"
    );
    Ok(())
}

fn hex_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn cgroup_args(command: &mut Command, budget: Budget, parent: Option<&str>) -> Result<()> {
    let cpu = budget
        .cpu_limit_millis
        .checked_mul(100)
        .context("CPU quota overflow")?;
    ensure!(
        cpu >= 1000 && budget.memory_bytes != 0,
        "invalid Podman CPU/memory budget"
    );
    let memory = budget.memory_bytes.to_string();
    command.args([
        "--cgroupns=private",
        "--cpu-period=100000",
        "--cpu-quota",
        &cpu.to_string(),
        "--pids-limit=256",
        "--memory",
        &memory,
        "--memory-swap",
        &memory,
    ]);
    if let Some(parent) = parent {
        command.args(["--cgroups=no-conmon", "--cgroup-parent", parent]);
    }
    Ok(())
}

fn read_capacity_reason(stderr: impl Read) -> io::Result<Option<String>> {
    const LIMIT: usize = 1024;
    const PREFIX: &[u8] = b"refusing isolation or capacity: ";
    let mut stderr = BufReader::new(stderr);
    let mut line = Vec::with_capacity(LIMIT);
    while (&mut stderr)
        .take(LIMIT as u64)
        .read_until(b'\n', &mut line)?
        != 0
    {
        let truncated = line.len() == LIMIT && !line.ends_with(b"\n");
        if let Some(reason) = line.strip_prefix(PREFIX) {
            let reason = reason.strip_suffix(b"\n").unwrap_or(reason);
            if !reason.is_empty() {
                let mut reason: String = String::from_utf8_lossy(reason)
                    .chars()
                    .flat_map(char::escape_debug)
                    .collect();
                if truncated {
                    reason.push('…');
                }
                io::copy(&mut stderr, &mut io::sink())?;
                return Ok(Some(reason));
            }
        }
        if truncated {
            stderr.skip_until(b'\n')?;
        }
        line.clear();
    }
    Ok(None)
}

pub(crate) struct YoctoAttached {
    inner: Arc<Inner>,
    slot: u32,
    child: Option<Child>,
    id: Option<String>,
    status: Option<ExitStatus>,
    cleanup_started: bool,
}

impl YoctoAttached {
    pub(crate) fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.as_mut()?.stdin.take()
    }

    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.as_mut()?.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.as_mut()?.stderr.take()
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none()
            && let Some(child) = &mut self.child
        {
            self.status = child.try_wait()?;
        }
        Ok(self.status)
    }

    fn wait_until(&mut self, deadline: Instant) -> Result<ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            ensure!(
                Instant::now() < deadline,
                "Podman attach process did not exit"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) fn reap(mut self, clean: bool) -> Result<()> {
        let exit = if clean {
            self.wait_until(Instant::now() + REAP_TIMEOUT)
                .and_then(|status| {
                    ensure!(status.success(), "Podman workload exited with {status}");
                    Ok(())
                })
        } else {
            Ok(())
        };
        self.remove().map_err(ReapError::new)?;
        exit
    }

    fn remove(&mut self) -> Result<()> {
        self.cleanup_started = true;
        let stop = match &self.child {
            Some(child) if self.status.is_none() => {
                match kill_process_group(Pid::from_child(child), Signal::KILL) {
                    Ok(()) | Err(Errno::SRCH) => {
                        self.wait_until(Instant::now() + REAP_TIMEOUT).map(|_| ())
                    }
                    Err(error) => Err(error).context("stop Podman attach process group"),
                }
            }
            _ => Ok(()),
        };
        let removal = self
            .inner
            .remove(&self.inner.name(self.slot), self.id.as_deref());
        stop.and(removal)?;
        self.inner.release(self.slot)
    }
}

impl Drop for YoctoAttached {
    fn drop(&mut self) {
        if !self.cleanup_started
            && let Err(error) = self.remove()
        {
            tracing::error!(slot = self.slot, %error, "quarantined Podman slot after failed reap");
        }
    }
}

fn check_objects(slot: &Path, path: &Path, file: &File) -> Result<()> {
    ensure!(
        path.starts_with(slot.join("input"))
            && path.canonicalize()?.as_os_str() == path.as_os_str(),
        "objects path is not inside the slot input directory"
    );
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    ensure!(
        named.is_file()
            && named.nlink() == 1
            && named.uid() == rustix::process::geteuid().as_raw()
            && named.mode() & 0o7777 == 0o444
            && (named.dev(), named.ino()) == (opened.dev(), opened.ino()),
        "Podman objects path is not the immutable input file"
    );
    Ok(())
}

pub(super) enum YoctoMount<'a> {
    Downloads(&'a Path),
    SstateMirror(&'a Path),
    SourceAuth(&'a Path),
    Previous(&'a Path),
    Bitbake(&'a Path),
    BitbakeSource(&'a Path),
    Layer { name: &'a str, path: &'a Path },
    Progress(&'a Path),
    Work(&'a Path),
    Tmp(&'a Path),
}

fn add_yocto_mounts(
    command: &mut Command,
    slot: &Path,
    stage: Stage,
    mounts: &[YoctoMount<'_>],
) -> Result<()> {
    let mut targets = HashSet::new();
    for mount in mounts {
        let (path, expected, target, options) = match *mount {
            YoctoMount::Downloads(path) => (
                path,
                slot.join("input/yocto/downloads"),
                Cow::Borrowed("/ubs/downloads"),
                "ro,noexec",
            ),
            YoctoMount::SstateMirror(path) => (
                path,
                slot.join("input/yocto/sstate-mirror"),
                Cow::Borrowed("/ubs/sstate-mirror"),
                "ro,noexec",
            ),
            YoctoMount::SourceAuth(path) => {
                ensure!(
                    stage.needs_source_network(),
                    "Yocto source credentials require a source stage"
                );
                (
                    path,
                    slot.join("input/yocto/source-auth"),
                    Cow::Borrowed("/ubs/source-auth"),
                    "ro,noexec",
                )
            }
            YoctoMount::Previous(path) => {
                ensure!(
                    stage == Stage::Plan,
                    "Yocto previous inputs require the plan stage"
                );
                (
                    path,
                    slot.join("input/yocto/previous"),
                    Cow::Borrowed("/ubs/previous"),
                    "ro,noexec",
                )
            }
            YoctoMount::Bitbake(path) => (
                path,
                slot.join("input/yocto/bitbake"),
                Cow::Borrowed("/ubs/bitbake"),
                "ro,noexec",
            ),
            YoctoMount::BitbakeSource(path) => (
                path,
                slot.join("input/yocto/bitbake/source"),
                Cow::Borrowed("/ubs/bitbake/source"),
                "ro,exec",
            ),
            YoctoMount::Progress(path) => (
                path,
                slot.join("input/yocto/sockets"),
                Cow::Borrowed("/ubs/sockets"),
                "ro,noexec",
            ),
            YoctoMount::Work(path) => (
                path,
                slot.join("root/yocto"),
                Cow::Borrowed("/ubs/work"),
                "rw,exec",
            ),
            YoctoMount::Tmp(path) => (
                path,
                slot.join("tmp/yocto"),
                Cow::Borrowed("/tmp"),
                "rw,noexec",
            ),
            YoctoMount::Layer { name, path } => {
                ensure!(layer_name(name), "invalid Yocto layer directory name");
                (
                    path,
                    slot.join("input/yocto/layers").join(name),
                    Cow::Owned(format!("/ubs/layers/{name}")),
                    "ro,exec",
                )
            }
        };
        ensure!(
            path.as_os_str() == expected.as_os_str()
                && path.canonicalize()?.as_os_str() == path.as_os_str(),
            "unexpected Yocto mount source {}",
            path.display()
        );
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir()
                && metadata.uid() == rustix::process::geteuid().as_raw()
                && metadata.mode() & 0o022 == 0,
            "untrusted Yocto mount source {}",
            path.display()
        );
        if matches!(mount, YoctoMount::Progress(_)) {
            verify_progress(path)?;
        }
        // All sources are exclusive to this attempt. The parent BitBake bind
        // already chowns its source tree recursively.
        let ownership = if matches!(mount, YoctoMount::BitbakeSource(_)) {
            ""
        } else {
            ",U"
        };
        bind(
            command,
            path,
            &target,
            &format!("{options},nosuid,nodev,rprivate{ownership}"),
        )?;
        ensure!(targets.insert(target), "duplicate Yocto mount destination");
    }
    ensure!(
        [
            "/ubs/downloads",
            "/ubs/sstate-mirror",
            "/ubs/bitbake",
            "/ubs/bitbake/source",
            "/ubs/sockets",
            "/ubs/work",
            "/tmp"
        ]
        .into_iter()
        .all(|target| targets.contains(target)),
        "required Yocto mount missing",
    );
    Ok(())
}

fn layer_name(name: &str) -> bool {
    fn base(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+')
    }
    let mut bytes = name.bytes();
    name.len() <= 255
        && bytes.next().is_some_and(base)
        && bytes.all(|byte| base(byte) || matches!(byte, b'.' | b'-'))
}

fn verify_progress(path: &Path) -> Result<()> {
    let uid = rustix::process::geteuid().as_raw();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        ensure!(
            entry.file_name() == "progress"
                && meta.file_type().is_socket()
                && meta.nlink() == 1
                && meta.uid() == uid
                && meta.mode() & 0o7777 == 0o600,
            "Yocto progress mount may expose only the private, worker-owned progress socket"
        );
    }
    Ok(())
}

fn bind(command: &mut Command, source: &Path, target: &str, options: &str) -> Result<()> {
    let path = bind_path(source)?;
    command.args(["--volume", &format!("{path}:{target}:{options}")]);
    Ok(())
}

fn bind_path(path: &Path) -> Result<&str> {
    let string = path.to_str().context("non-UTF-8 Podman bind source")?;
    ensure!(
        path.is_absolute()
            && string != "/"
            && string
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/_.-+".contains(&byte))
            && string[1..]
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..")),
        "unsupported Podman path: {}",
        path.display(),
    );
    Ok(string)
}

// Only a pinned tool image executes this setup. SYS_ADMIN and SETPCAP are
// transient, never available to the runner or any package code.
const ROOT_SETUP: &str = r#"umask 022
test -p /proc/self/fd/0
test -p /proc/self/fd/1
test -p /proc/self/fd/2
mount --make-rprivate /
# The slot directory belongs to the unmapped worker UID. RPMs that carry
# a root directory entry must be able to set metadata on the buildroot.
mkdir -m 0755 /buildroot/rootfs
# Stage the bind on the writable shm mount, not on the read-only /dev.
mkdir -m 0700 /dev/shm/.ubs-buildroot
mount --bind /buildroot/rootfs /dev/shm/.ubs-buildroot
umount /buildroot
mount --move /dev/shm/.ubs-buildroot /buildroot
mount -o remount,bind,rw,exec,nosuid,nodev /buildroot
rmdir /dev/shm/.ubs-buildroot
for dir in /buildroot/proc /buildroot/run /buildroot/dev; do
    mkdir -- "$dir"
done
mount -t proc -o ro,nosuid,nodev,noexec proc /buildroot/proc
mount -t tmpfs -o size=1m,nr_inodes=64,mode=0755,nosuid,nodev,noexec tmpfs /buildroot/dev
mkdir /buildroot/dev/pts /buildroot/dev/shm
for device in null zero random urandom tty; do
    dest=/buildroot/dev/$device
    : > "$dest"
    mount --bind "/dev/$device" "$dest"
    mount -o remount,bind,ro,nosuid,dev,noexec "$dest"
done
mount -t devpts -o newinstance,max=128,ptmxmode=0666,mode=0620,nosuid,noexec devpts /buildroot/dev/pts
ln -s pts/ptmx /buildroot/dev/ptmx
mount -t tmpfs -o size=16m,nr_inodes=4096,mode=1777,nosuid,nodev,noexec tmpfs /buildroot/dev/shm
mount -t tmpfs -o size=16m,nr_inodes=4096,mode=0755,nosuid,nodev,noexec tmpfs /buildroot/run
exec /usr/bin/setpriv --bounding-set=-sys_admin,-setpcap --inh-caps=-all --ambient-caps=-all /usr/local/bin/ubs-builder-runner "$@""#;

const YOCTO_GATE: &str = r#"
import os
import socket
import sys
from pathlib import Path
status = dict(line.split(':', 1) for line in Path('/proc/self/status').read_text().splitlines())
read = lambda path: Path(path).read_text().strip()
assert os.getpid() == 1 and os.getuid() == os.getgid() == 1000
assert status['NoNewPrivs'].strip() == '1' and status['Seccomp'].strip() == '2'
for key in ('CapInh', 'CapPrm', 'CapEff', 'CapBnd', 'CapAmb'):
    assert int(status[key], 16) == 0
assert read('/proc/self/cgroup') == '0::/'
assert read('/sys/fs/cgroup/pids.max') == '256'
assert read('/sys/fs/cgroup/memory.swap.max') == '0'
assert read('/sys/fs/cgroup/memory.max') == os.environ.pop('UBS_MEMORY_BYTES')
assert read('/sys/fs/cgroup/cpu.max') == f"{int(os.environ.pop('UBS_CPU_MILLIS')) * 100} 100000"
mode = sys.argv[1]
interfaces = {name for _, name in socket.if_nameindex()}
if mode in ('resolve', 'fetch'):
    def require_source(condition, reason):
        if not condition:
            print(f"Podman Yocto source network refused: {reason}", file=sys.stderr)
            raise SystemExit(125)
    require_source('lo' in interfaces and len(interfaces) == 2,
                   'expected one source interface')
    routes = [line.split() for line in read('/proc/net/route').splitlines()[1:]]
    require_source(any(route[0] in interfaces - {'lo'} and route[1] == '00000000'
                       and int(route[3], 16) & 0x3 == 0x3 for route in routes),
                   'missing IPv4 default route')
    resolver = [line.split() for line in read('/etc/resolv.conf').splitlines()
                if line.strip() and not line.lstrip().startswith(('#', ';'))]
    require_source([entry for entry in resolver if entry[0] == 'nameserver']
                   == [['nameserver', sys.argv[2]]], 'unexpected DNS server')
    require_source(not any(entry[0] == 'domain' or
                           (entry[0] == 'search' and entry[1:] != ['.']) for entry in resolver),
                   'unexpected DNS search domain')
else:
    assert mode in ('plan', 'build') and interfaces == {'lo'}
for path in ('/', '/sys/fs/cgroup', '/ubs/bitbake', '/ubs/bitbake/source', '/ubs/downloads',
             '/ubs/sstate-mirror', '/ubs/sockets'):
    assert os.statvfs(path).f_flag & os.ST_RDONLY
os.environ['UBS_PODMAN_WORKSPACE'] = '1'
os.execv('/usr/bin/python3', ('/usr/bin/python3', '-E', '-B', '/opt/ubs/runner/main.py', mode))
"#;

#[cfg(test)]
mod tests {
    use std::{
        io::Write as _,
        os::unix::{
            fs::PermissionsExt as _,
            net::{UnixListener, UnixStream},
        },
    };

    use super::*;

    #[test]
    fn root_setup_makes_mounts_private_before_buildroot_mounts_and_privilege_drop() {
        let private = ROOT_SETUP
            .lines()
            .position(|line| line.trim() == "mount --make-rprivate /")
            .expect("missing recursive private mount propagation setup");
        let replace_root = ROOT_SETUP
            .lines()
            .position(|line| line == "umount /buildroot")
            .expect("missing unmount of the slot directory");
        assert_eq!(
            ROOT_SETUP.lines().nth(replace_root + 1),
            Some("mount --move /dev/shm/.ubs-buildroot /buildroot")
        );
        let first_buildroot_mount = ROOT_SETUP
            .lines()
            .position(|line| {
                let mut fields = line.split_ascii_whitespace();
                fields.next() == Some("mount")
                    && fields
                        .last()
                        .is_some_and(|dest| dest.starts_with("/buildroot/"))
            })
            .expect("missing buildroot mount");
        let drop_privileges = ROOT_SETUP
            .lines()
            .position(|line| line.trim_start().starts_with("exec /usr/bin/setpriv "))
            .expect("missing privilege drop");

        assert!(private < replace_root && replace_root + 1 < first_buildroot_mount);
        assert!(first_buildroot_mount < drop_privileges);
    }

    #[test]
    fn podman_cgroup_argv_preserves_isolation_and_limits_with_or_without_delegation() -> Result<()>
    {
        let parent = r"/system.slice/ubs\x2dworker.service";
        for delegated in [None, Some(parent)] {
            let mut command = Command::new("podman");
            cgroup_args(
                &mut command,
                Budget {
                    cpu_limit_millis: 1500,
                    memory_bytes: 4096,
                    disk_bytes: 4096,
                    jobs: 1,
                },
                delegated,
            )?;
            let mut expected = vec![
                "--cgroupns=private",
                "--cpu-period=100000",
                "--cpu-quota",
                "150000",
                "--pids-limit=256",
                "--memory",
                "4096",
                "--memory-swap",
                "4096",
            ];
            if delegated.is_some() {
                expected.extend(["--cgroups=no-conmon", "--cgroup-parent", parent]);
            }
            assert!(command.get_args().eq(expected));
        }
        Ok(())
    }

    #[test]
    fn podman_stderr_only_returns_a_nonempty_runner_diagnosis() -> Result<()> {
        let stderr = b"unrelated\nnot refusing isolation or capacity: ignored\n\
                       refusing isolation or capacity: \n\
                       refusing isolation or capacity: cpu.max\x1b\r missing\n";
        assert_eq!(
            read_capacity_reason(&stderr[..])?.as_deref(),
            Some(r"cpu.max\u{1b}\r missing")
        );
        assert_eq!(read_capacity_reason(&b"stderr only\n"[..])?, None);
        Ok(())
    }

    #[test]
    fn podman_stderr_drains_large_lines_before_and_after_a_bounded_reason() -> Result<()> {
        let (reader, mut writer) = UnixStream::pair()?;
        reader.set_read_timeout(Some(Duration::from_secs(2)))?;
        let worker = thread::spawn(move || -> io::Result<()> {
            let noise = [b'x'; 4096];
            for _ in 0..64 {
                writer.write_all(&noise)?;
            }
            writer.write_all(b"\nrefusing isolation or capacity: memory.max ")?;
            for _ in 0..64 {
                writer.write_all(&noise)?;
            }
            Ok(())
        });
        let reason = read_capacity_reason(reader)?.context("missing runner diagnosis")?;
        worker.join().expect("stderr writer panicked")?;
        assert!(reason.starts_with("memory.max "));
        assert!(reason.ends_with('…'));
        assert!(reason.len() <= 1024);
        Ok(())
    }

    #[test]
    fn podman_shared_memory_args_keep_supported_mount_options() {
        let mut command = Command::new("podman");
        shared_memory_args(&mut command);
        assert!(command.get_args().eq([
            "--shm-size=16m",
            "--tmpfs=/dev/shm:rw,noexec,nosuid,nodev,size=16m,mode=1777",
        ]));
    }

    #[test]
    fn offline_podman_disables_network_without_dns_options() {
        let mut command = Command::new("podman");
        VerifiedNetwork::args(&mut command, None);
        assert!(command.get_args().eq(["--network=none"]));
    }

    #[test]
    fn podman_source_network_must_be_exact_and_routable_without_embedded_dns() -> Result<()> {
        let id = "f".repeat(64);
        let inspected = serde_json::json!({
            "id": id, "name": "source-3-0", "driver": "bridge", "internal": false,
            "dns_enabled": false, "ipv6_enabled": false,
            "subnets": [{"subnet": "192.0.2.0/24", "gateway": "192.0.2.1"}],
        });
        let dns = "192.0.2.53".parse()?;
        let verify =
            |network| inspect_source_network(&serde_json::to_vec(&[network])?, "source-3-0", dns);
        let source = verify(inspected.clone())?;
        assert_eq!(source.id, id);
        for (key, value) in [
            ("name", serde_json::json!("another-network")),
            ("driver", serde_json::json!("macvlan")),
            ("id", serde_json::json!("f")),
            ("internal", true.into()),
            ("dns_enabled", true.into()),
            ("ipv6_enabled", true.into()),
            ("subnets", serde_json::json!([])),
            ("options", serde_json::json!({"no_default_route": "true"})),
            ("network_dns_servers", serde_json::json!(["192.0.2.99"])),
        ] {
            let mut invalid = inspected.clone();
            invalid[key] = value;
            assert!(verify(invalid).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn only_the_progress_socket_can_be_exposed_to_yocto() -> Result<()> {
        let root = tempfile::tempdir()?;
        let progress = root.path().join("progress");
        let _progress = UnixListener::bind(&progress)?;
        fs::set_permissions(&progress, fs::Permissions::from_mode(0o600))?;
        verify_progress(root.path())?;

        let cache = root.path().join("sstate.sock");
        let _cache = UnixListener::bind(&cache)?;
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o600))?;
        assert!(verify_progress(root.path()).is_err());
        Ok(())
    }

    #[test]
    fn rejects_bind_argument_injection() -> Result<()> {
        for path in [
            "relative",
            "/",
            "/workspace//root",
            "/workspace/../root",
            "/workspace:U",
            "/workspace,exec",
            "/workspace\n--privileged",
        ] {
            assert!(bind_path(Path::new(path)).is_err(), "{path}");
        }
        assert_eq!(
            bind_path(Path::new("/workspace/0/root"))?,
            "/workspace/0/root"
        );
        Ok(())
    }

    #[test]
    fn rejects_layer_destination_traversal_and_options() {
        for name in ["", ".", "..", "/outside", "good:U", "good,exec", "a/b"] {
            assert!(!layer_name(name), "{name}");
        }
        assert!(layer_name("meta-board_0.1+test"));
    }
}
