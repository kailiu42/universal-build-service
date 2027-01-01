//! Trusted rootless OCI launcher. Workload code does not control Podman argv.

mod probe;
mod quota;

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            process::CommandExt as _,
        },
    },
    path::Path,
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::Errno,
    process::{Pid, Signal, kill_process_group},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use ubs_builder::{
    container::{ContainerConnection, ContainerLaunch},
    core::Budget,
    driver::ReapError,
};
use ubs_model::types::PackageFormat;

use crate::config::WorkerConfig;

const OWNER_LABEL: &str = "io.universalbuildservice.quota-owner";
const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const REAP_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) struct Podman {
    inner: Arc<Inner>,
    package: HashMap<PackageFormat, (String, String)>,
}

struct Inner {
    layout: quota::Layout,
    engine: probe::Engine,
    owner: String,
    userns_size: u32,
    slots: u32,
    // An occupied entry is either live or quarantined. Only a verified reap
    // clears it, including when the builder drops a connection without finish.
    occupied: Mutex<HashSet<u32>>,
    yocto_images: Mutex<HashSet<String>>,
}

impl Podman {
    pub(crate) async fn open(config: &WorkerConfig) -> Result<Self> {
        let settings = config
            .podman()
            .context("missing Podman provider settings")?
            .clone();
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
            let engine = probe::Engine::open()?;
            let layout = quota::Layout::open(&settings, slots)?;
            let owner = format!(
                "ubs-{}",
                hex::encode(Sha256::digest(settings.quota_root.as_os_str().as_encoded_bytes()))
            );
            let inner = Arc::new(Inner {
                layout,
                engine,
                owner,
                userns_size: settings.userns_size,
                slots,
                occupied: Mutex::new(HashSet::new()),
                yocto_images: Mutex::new(HashSet::new()),
            });
            inner.recover()?;
            inner.engine.require_no_job_cgroups()?;
            for slot in 0..slots {
                inner.clear(slot)?;
            }
            let mut provider = Self { inner, package: HashMap::new() };
            for (format, reference) in package {
                let (_, digest) = reference.rsplit_once('@').context("missing Package image manifest digest")?;
                let qualified = provider.inner.engine.inspect_image(&reference, digest)
                    .and_then(|id| {
                        provider.probe_package(&id, format == PackageFormat::Arch)?;
                        Ok(id)
                    });
                let id = match qualified {
                    Ok(id) => id,
                    Err(error) if error.downcast_ref::<ReapError>().is_some() => return Err(error),
                    Err(error) => {
                        provider.inner.engine.check()?;
                        provider.inner.layout.check()?;
                        tracing::warn!(?format, error = %format!("{error:#}"), "withholding failed Podman Package format");
                        continue;
                    }
                };
                if provider.package.is_empty() {
                    provider.inner.probe_automatic_namespaces(&id, false)?;
                }
                provider.package.insert(format, (reference, id));
            }
            Ok(provider)
        })
        .await
        .context("join Podman host qualification")?
    }

    pub(crate) fn qualifies_package(&self, format: PackageFormat) -> bool {
        self.package.contains_key(&format)
    }

    pub(crate) fn check_host(&self) -> Result<()> {
        self.inner.engine.check_active()?;
        self.inner.layout.check()
    }

    pub(crate) fn cleanup_slot(&self, slot: u32) -> Result<()> {
        let result = (|| {
            self.inner.reserve(slot)?;
            self.inner.remove(&self.inner.name(slot), None)?;
            self.inner.clear(slot)?;
            self.inner.release(slot)
        })();
        result.map_err(|error| ReapError::new(error).into())
    }

    pub(crate) fn restore_yocto_output(&self, slot: u32) -> Result<()> {
        let restore = || -> Result<()> {
            self.inner.reserve(slot)?;
            require_absent(&self.inner.engine, &self.inner.name(slot))?;
            let layout = self.inner.layout.slot(slot)?;
            let work = layout.path("root").join("yocto");
            ensure!(
                fs::symlink_metadata(&work)?.is_dir()
                    && work.canonicalize()?.as_os_str() == work.as_os_str(),
                "Yocto output directory was replaced",
            );
            // The OCI process is gone. In the rootless storage namespace 0:0
            // denotes the worker's host UID/GID. Keep the walk within the
            // already-verified mount and never dereference workload symlinks.
            probe::capture(
                self.inner
                    .engine
                    .command_for(Duration::from_secs(30))
                    .args(["unshare", "/usr/bin/find", "-P"])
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
    ) -> Result<ContainerConnection> {
        let (_, id) = self
            .package
            .values()
            .find(|(reference, _)| reference == image)
            .context("package image has not been qualified by Podman")?;
        let layout = self.inner.layout.slot(slot)?;
        ensure!(
            layout.root_bytes() == launch.budget.disk_bytes,
            "Package grant does not match root quota"
        );
        check_objects(layout, objects_path, launch.objects)?;
        let mut attached = self.start_package(PackageStart {
            slot,
            layout,
            image: id,
            objects: objects_path,
            budget: launch.budget,
            setfcap: launch.setfcap,
            probe: false,
            argv: &launch.args,
            deadline: launch.deadline,
        })?;
        let pipes = attached.take_stdin().zip(attached.take_stdout());
        let Some((input, output)) = pipes else {
            attached.reap(false)?;
            bail!("Podman runner did not supply private pipes");
        };
        Ok(ContainerConnection::new(
            File::from(OwnedFd::from(input)),
            File::from(OwnedFd::from(output)),
            move |clean| attached.reap(clean),
        ))
    }

    fn probe_package(&self, image: &str, setfcap: bool) -> Result<()> {
        let run = || -> Result<()> {
            let layout = self.inner.layout.slot(0)?;
            let mut object = tempfile::NamedTempFile::new_in(layout.path("input"))?;
            object.write_all(b"ubs-podman-probe")?;
            object
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o444))?;
            let deadline = Instant::now() + PROBE_TIMEOUT;
            let budget = Budget {
                cpu_limit_millis: 100,
                memory_bytes: 64 << 20,
                disk_bytes: layout.root_bytes(),
                jobs: 1,
            };
            let mut attached = self.start_package(PackageStart {
                slot: 0,
                layout,
                image,
                objects: object.path(),
                budget,
                setfcap,
                probe: true,
                argv: &[],
                deadline,
            })?;
            drop(attached.take_stdin());
            let result = attached.wait_until(deadline);
            attached.reap(result.is_ok())?;
            result?;
            object.close()?;
            Ok(())
        };
        let result = run();
        if result
            .as_ref()
            .is_err_and(|error| error.downcast_ref::<ReapError>().is_some())
        {
            return result;
        }
        self.cleanup_slot(0)?;
        result
    }

    fn start_package(&self, start: PackageStart<'_>) -> Result<YoctoAttached> {
        let PackageStart {
            slot,
            layout,
            image,
            objects,
            budget,
            setfcap,
            probe,
            argv,
            deadline,
        } = start;
        let root = layout.path("root");
        ensure!(
            fs::read_dir(&root)?.next().is_none(),
            "Package root project is not empty"
        );
        let mut command = self.inner.create(slot, budget, deadline)?;
        command
            .arg(format!("--userns=auto:size={}", self.inner.userns_size))
            .args([
                "--user=0:0",
                "--cap-add=CHOWN,DAC_OVERRIDE,FOWNER,KILL,SETGID,SETUID,SYS_CHROOT,SYS_ADMIN,SETPCAP",
                "--entrypoint=/usr/bin/sh",
                "--env",
                &format!("UBS_PROBE_CPU={}", budget.cpu_limit_millis),
                "--env",
                &format!("UBS_PROBE_MEMORY={}", budget.memory_bytes),
                "--env",
                &format!("UBS_PROBE_ROOT={}", budget.disk_bytes),
            ]);
        if setfcap {
            command.args(["--cap-add=SETFCAP", "--env=UBS_PROBE_SETFCAP=1"]);
        }
        bind(
            &mut command,
            &root,
            "/buildroot",
            "rw,exec,nosuid,nodev,rprivate,Z",
        )?;
        bind(
            &mut command,
            objects,
            "/objects",
            "ro,noexec,nosuid,nodev,rprivate,Z",
        )?;
        command
            .args(["--", image, "-ec", ROOT_SETUP, "ubs-setup"])
            .arg(if probe { "probe" } else { "run" })
            .arg(PACKAGE_PROBE)
            .args(argv);
        self.inner.start(
            slot,
            command,
            deadline,
            if probe {
                Stdio::inherit()
            } else {
                Stdio::null()
            },
        )
    }

    pub(crate) fn inspect_yocto_image(&self, reference: &str, digest: &str) -> Result<String> {
        let digest = if digest.starts_with("sha256:") {
            digest.to_owned()
        } else {
            format!("sha256:{digest}")
        };
        let id = self.inner.engine.inspect_image(reference, &digest)?;
        if self.package.is_empty() {
            self.inner.probe_automatic_namespaces(&id, true)?;
        }
        self.inner
            .yocto_images
            .lock()
            .map_err(|_| anyhow::anyhow!("Podman image state poisoned"))?
            .insert(id.clone());
        Ok(id)
    }

    pub(crate) fn launch_yocto(
        &self,
        slot: u32,
        image: &str,
        budget: Budget,
        mounts: &[YoctoMount<'_>],
    ) -> Result<YoctoAttached> {
        self.start_yocto(slot, image, budget, mounts, false)
    }

    pub(crate) fn probe_yocto(
        &self,
        slot: u32,
        image: &str,
        budget: Budget,
        mounts: &[YoctoMount<'_>],
    ) -> Result<YoctoAttached> {
        self.start_yocto(slot, image, budget, mounts, true)
    }

    fn start_yocto(
        &self,
        slot: u32,
        image: &str,
        budget: Budget,
        mounts: &[YoctoMount<'_>],
        qualification: bool,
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
        let layout = self.inner.layout.slot(slot)?;
        ensure!(
            layout.root_bytes() == budget.disk_bytes,
            "Yocto grant does not match root quota"
        );
        let deadline = Instant::now() + PROBE_TIMEOUT;
        let mut command = self.inner.create(slot, budget, deadline)?;
        command
            .arg(format!("--userns=auto:size={}", self.inner.userns_size))
            .args([
                "--user=1000:1000",
                "--entrypoint=/usr/bin/python3",
                &format!("--env=UBS_CPU_MILLIS={}", budget.cpu_limit_millis),
                &format!("--env=UBS_MEMORY_BYTES={}", budget.memory_bytes),
            ]);
        add_yocto_mounts(&mut command, layout, mounts)?;
        command.args(["--", image, "-E", "-B", "-c", YOCTO_GATE]);
        if qualification {
            command.arg(super::podman_yocto::PROBE);
        }
        self.inner.start(slot, command, deadline, Stdio::piped())
    }
}

struct PackageStart<'a> {
    slot: u32,
    layout: &'a quota::Slot,
    image: &'a str,
    objects: &'a Path,
    budget: Budget,
    setfcap: bool,
    probe: bool,
    argv: &'a [&'a str],
    deadline: Instant,
}

impl Inner {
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

    fn create(&self, slot: u32, budget: Budget, deadline: Instant) -> Result<Command> {
        self.engine.check()?;
        let cpu = budget
            .cpu_limit_millis
            .checked_mul(100)
            .context("CPU quota overflow")?;
        ensure!(
            cpu >= 1000 && budget.memory_bytes != 0,
            "invalid Podman CPU/memory budget"
        );
        let memory = budget.memory_bytes.to_string();
        let mut command = self.engine.command_until(deadline)?;
        command.args([
            "create",
            "--interactive",
            "--pull=never",
            "--network=none",
            "--no-hosts",
            "--no-hostname",
            "--dns=none",
            "--pid=private",
            "--ipc=private",
            "--uts=private",
            "--cgroupns=private",
            "--cgroups=no-conmon",
            "--cgroup-parent",
            self.engine.cgroup(),
            "--cpu-period=100000",
            "--cpu-quota",
            &cpu.to_string(),
            "--pids-limit=256",
            "--memory",
            &memory,
            "--memory-swap",
            &memory,
            "--shm-size=16m",
            "--tmpfs=/dev/shm:rw,noexec,nosuid,nodev,size=16m,nr_inodes=4096,mode=1777",
            "--http-proxy=false",
            "--unsetenv-all",
            "--env",
            &format!("PATH={PATH}"),
            "--security-opt=no-new-privileges",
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
        Ok(command)
    }

    fn start(
        self: &Arc<Self>,
        slot: u32,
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

    fn probe_automatic_namespaces(self: &Arc<Self>, image: &str, python: bool) -> Result<()> {
        let budget = Budget {
            cpu_limit_millis: 100,
            memory_bytes: 64 << 20,
            disk_bytes: 0,
            jobs: 1,
        };
        let launch = |slot| -> Result<YoctoAttached> {
            let deadline = Instant::now() + PROBE_TIMEOUT;
            let mut create = self.create(slot, budget, deadline)?;
            create
                .arg(format!("--userns=auto:size={}", self.userns_size))
                .arg("--user=0:0");
            if python {
                create.args([
                    "--entrypoint=/usr/bin/python3",
                    "--",
                    image,
                    "-c",
                    "import sys; sys.stdout.write('1'); sys.stdout.flush(); sys.stdin.read()",
                ]);
            } else {
                create.args([
                    "--entrypoint=/usr/bin/sh",
                    "--",
                    image,
                    "-ec",
                    "printf 1; read -r _",
                ]);
            }
            let mut attached = self.start(slot, create, deadline, Stdio::inherit())?;
            if let Err(error) = attached.wait_ready(deadline) {
                attached.reap(false)?;
                return Err(error);
            }
            Ok(attached)
        };
        // These run before registration, with neither quota nor relay mounts.
        qualify_namespace_capacity(
            self.slots,
            launch,
            |running| {
                let mut uids = Vec::new();
                let mut gids = Vec::new();
                for attached in running {
                    let (uid, gid) = self.maps(
                        attached
                            .id
                            .as_deref()
                            .context("missing namespace probe ID")?,
                    )?;
                    uids.extend(uid);
                    gids.extend(gid);
                }
                probe::disjoint(&mut uids)?;
                probe::disjoint(&mut gids)?;
                self.engine.check_active()
            },
            |attached| attached.reap(false),
        )
    }

    fn maps(&self, id: &str) -> Result<(Vec<probe::IdRange>, Vec<probe::IdRange>)> {
        let output = probe::capture(
            self.engine.command(true).args([
                "container",
                "inspect",
                "--format={{.State.Pid}}",
                "--",
                id,
            ]),
            "inspect live Podman namespace probe",
        )?;
        let pid: u32 = std::str::from_utf8(&output.stdout)?.trim().parse()?;
        ensure!(pid > 1, "Podman namespace probe is not running");
        let base = format!("/proc/{pid}");
        let cgroup = fs::read_to_string(format!("{base}/cgroup"))?;
        ensure!(
            cgroup.trim().strip_prefix("0::") == Some(self.engine.container_cgroup(id).as_str()),
            "Podman probe is not in its dedicated delegated cgroup"
        );
        Ok((
            probe::mapped_ranges(
                &fs::read_to_string(format!("{base}/uid_map"))?,
                self.userns_size,
                rustix::process::geteuid().as_raw(),
            )?,
            probe::mapped_ranges(
                &fs::read_to_string(format!("{base}/gid_map"))?,
                self.userns_size,
                rustix::process::getegid().as_raw(),
            )?,
        ))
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
            return expected.map_or(Ok(()), |id| {
                require_absent(&self.engine, id)?;
                self.engine.require_dead_cgroup(id)
            });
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
        require_absent(&self.engine, name)?;
        self.engine.require_dead_cgroup(id)
    }

    fn clear(&self, slot: u32) -> Result<()> {
        let layout = self.layout.slot(slot)?;
        if projects_empty(layout)? {
            return Ok(());
        }
        // The root may belong to an automatic subuid. The ordinary rootless
        // storage namespace maps those IDs, without granting host privileges.
        let mut command = self.engine.command_for(Duration::from_secs(30));
        command.args(["unshare", "/usr/bin/find"]);
        for role in quota::ROLES {
            command.arg(layout.path(role));
        }
        command.args(["-xdev", "-mindepth", "1", "-delete"]);
        probe::capture(&mut command, "clear verified Podman slot projects")?;
        ensure!(
            projects_empty(layout)?,
            "Podman slot projects are not empty"
        );
        Ok(())
    }
}

fn projects_empty(slot: &quota::Slot) -> Result<bool> {
    for role in quota::ROLES {
        if fs::read_dir(slot.path(role))?.next().transpose()?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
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

    fn wait_ready(&mut self, deadline: Instant) -> Result<()> {
        let pipe = self
            .child
            .as_mut()
            .and_then(|child| child.stdout.as_mut())
            .context("missing Podman probe readiness pipe")?;
        fcntl_setfl(&*pipe, fcntl_getfl(&*pipe)? | OFlags::NONBLOCK)?;
        loop {
            ensure!(
                Instant::now() < deadline,
                "Podman namespace probe did not become ready"
            );
            let mut marker = [0];
            match pipe.read(&mut marker) {
                Ok(1) if marker == *b"1" => return Ok(()),
                Ok(_) => bail!("Podman namespace probe exited before readiness"),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error).context("read Podman probe readiness"),
            }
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

fn qualify_namespace_capacity<T>(
    slots: u32,
    mut launch: impl FnMut(u32) -> Result<T>,
    verify: impl FnOnce(&[T]) -> Result<()>,
    mut reap: impl FnMut(T) -> Result<()>,
) -> Result<()> {
    let mut running = Vec::new();
    let result = (|| {
        for offset in 0..slots.max(2) {
            running.push(launch(u32::MAX - offset)?);
        }
        verify(&running)
    })();
    let mut cleanup = Ok(());
    for probe in running.into_iter().rev() {
        let reaped = reap(probe);
        cleanup = cleanup.and(reaped);
    }
    cleanup.and(result)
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

fn check_objects(slot: &quota::Slot, path: &Path, file: &File) -> Result<()> {
    ensure!(
        path.starts_with(slot.path("input"))
            && path.canonicalize()?.as_os_str() == path.as_os_str(),
        "objects path is not inside the slot input project"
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

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum YoctoMount<'a> {
    Downloads(&'a Path),
    Bitbake(&'a Path),
    BitbakeSource(&'a Path),
    Layer { name: &'a str, path: &'a Path },
    Sockets(&'a Path),
    Work(&'a Path),
    Tmp(&'a Path),
}

fn add_yocto_mounts(
    command: &mut Command,
    slot: &quota::Slot,
    mounts: &[YoctoMount<'_>],
) -> Result<()> {
    let mut targets = HashSet::new();
    for mount in mounts {
        let (path, expected, target, options) = match *mount {
            YoctoMount::Downloads(path) => (
                path,
                slot.path("input/yocto/downloads"),
                Cow::Borrowed("/ubs/downloads"),
                "ro,noexec",
            ),
            YoctoMount::Bitbake(path) => (
                path,
                slot.path("input/yocto/bitbake"),
                Cow::Borrowed("/ubs/bitbake"),
                "ro,noexec",
            ),
            YoctoMount::BitbakeSource(path) => (
                path,
                slot.path("input/yocto/bitbake/source"),
                Cow::Borrowed("/ubs/bitbake/source"),
                "ro,exec",
            ),
            YoctoMount::Sockets(path) => (
                path,
                slot.path("input/yocto/sockets"),
                Cow::Borrowed("/ubs/sockets"),
                "ro,noexec",
            ),
            YoctoMount::Work(path) => (
                path,
                slot.path("root/yocto"),
                Cow::Borrowed("/ubs/work"),
                "rw,exec",
            ),
            YoctoMount::Tmp(path) => (
                path,
                slot.path("tmp/yocto"),
                Cow::Borrowed("/tmp"),
                "rw,noexec",
            ),
            YoctoMount::Layer { name, path } => {
                ensure!(layer_name(name), "invalid Yocto layer directory name");
                (
                    path,
                    slot.path("input/yocto/layers").join(name),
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
        if matches!(mount, YoctoMount::Sockets(_)) {
            verify_sockets(path)?;
        }
        // All sources are exclusive to this attempt. The parent BitBake bind
        // already relabels and chowns its source tree recursively.
        let ownership = if matches!(mount, YoctoMount::BitbakeSource(_)) {
            ""
        } else {
            ",U,Z"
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

fn verify_sockets(path: &Path) -> Result<()> {
    let uid = rustix::process::geteuid().as_raw();
    for entry in fs::read_dir(path)? {
        let meta = fs::symlink_metadata(entry?.path())?;
        ensure!(
            meta.file_type().is_socket()
                && meta.nlink() == 1
                && meta.uid() == uid
                && meta.mode() & 0o7777 == 0o600,
            "Yocto relay mount may expose only private, worker-owned Unix sockets"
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
action=$1 probe=$2
shift 2
if test "$action" = probe; then
    exec /usr/bin/setpriv --bounding-set=-sys_admin,-setpcap --inh-caps=-all --ambient-caps=-all /usr/bin/sh -ec "$probe"
fi
unset UBS_PROBE_CPU UBS_PROBE_MEMORY UBS_PROBE_ROOT UBS_PROBE_SETFCAP
exec /usr/bin/setpriv --bounding-set=-sys_admin,-setpcap --inh-caps=-all --ambient-caps=-all /usr/local/bin/ubs-builder-runner "$@""#;

const PACKAGE_PROBE: &str = r#"
test "$$" = 1
test -x /usr/local/bin/ubs-builder-runner
test "$(cat /objects)" = ubs-podman-probe
test "$(cat /proc/self/cgroup)" = '0::/'
test "$(cat /sys/fs/cgroup/memory.max)" = "$UBS_PROBE_MEMORY"
test "$(cat /sys/fs/cgroup/memory.swap.max)" = 0
test "$(cat /sys/fs/cgroup/pids.max)" = 256
test "$(cat /sys/fs/cgroup/cpu.max)" = "$((UBS_PROBE_CPU * 100)) 100000"
test "$(stat -f -c %T /buildroot)" = xfs
set -- $(stat -f -c '%b %S' /buildroot)
test "$(($1 * $2))" = "$UBS_PROBE_ROOT"
grep -Eq '^NoNewPrivs:[[:blank:]]+1$' /proc/self/status
grep -Eq '^Seccomp:[[:blank:]]+2$' /proc/self/status
grep -Eq ':container_t:s0:c[0-9]+,c[0-9]+$' /proc/self/attr/current
awk -F: 'NR > 2 && $1 !~ /^[[:space:]]*lo$/ {exit 1}' /proc/net/dev
awk '$5 == "/" && $6 ~ /^ro(,|$)/ {root=1}
     $5 == "/objects" && $6 ~ /^ro(,|$)/ {objects=1}
     $5 == "/sys/fs/cgroup" && $6 ~ /^ro(,|$)/ {cgroup=1}
     $5 == "/buildroot" && $6 ~ /^rw(,|$)/ {scratch=1}
     $5 == "/buildroot/proc" && $6 ~ /^ro(,|$)/ {proc=1}
     END {exit !(root && objects && cgroup && scratch && proc)}' /proc/self/mountinfo
touch /buildroot/.ubs-probe
if test "${UBS_PROBE_SETFCAP:-}" = 1; then
    setcap cap_chown=ep /buildroot/.ubs-probe
fi
rm /buildroot/.ubs-probe
"#;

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
assert ':container_t:s0:c' in read('/proc/self/attr/current')
assert read('/proc/self/cgroup') == '0::/'
assert read('/sys/fs/cgroup/pids.max') == '256'
assert read('/sys/fs/cgroup/memory.swap.max') == '0'
assert read('/sys/fs/cgroup/memory.max') == os.environ.pop('UBS_MEMORY_BYTES')
assert read('/sys/fs/cgroup/cpu.max') == f"{int(os.environ.pop('UBS_CPU_MILLIS')) * 100} 100000"
assert {name for _, name in socket.if_nameindex()} == {'lo'}
for path in ('/', '/sys/fs/cgroup', '/ubs/bitbake', '/ubs/bitbake/source', '/ubs/downloads', '/ubs/sockets'):
    assert os.statvfs(path).f_flag & os.ST_RDONLY
if len(sys.argv) == 2:
    exec(sys.argv[1])
else:
    os.execv('/usr/bin/python3', ('/usr/bin/python3', '-E', '-B', '/opt/ubs/runner/main.py', 'build'))
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn namespace_capacity_holds_every_probe_and_reaps_even_on_failure() -> Result<()> {
        for (slots, available, overlap, failed_reap) in [
            (1, 2, None, None),
            (4, 4, None, None),
            (4, 2, None, None),
            (4, 4, Some(3), None),
            (4, 2, None, Some(1)),
        ] {
            let live = RefCell::new(HashSet::new());
            let reaped = RefCell::new(Vec::new());
            let result = qualify_namespace_capacity(
                slots,
                |id| {
                    let mut live = live.borrow_mut();
                    ensure!(live.len() < available, "subordinate IDs exhausted");
                    assert!(live.insert(id));
                    Ok(id)
                },
                |probes| {
                    assert_eq!(probes.len(), slots.max(2) as usize);
                    assert!(probes.iter().all(|id| live.borrow().contains(id)));
                    // Insert a late GID overlap, leaving every UID unique.
                    let mut groups = Vec::new();
                    for (index, _) in probes.iter().enumerate() {
                        let outside = 100_000
                            + if overlap == Some(index) {
                                0
                            } else {
                                index * 2000
                            };
                        groups.extend(probe::mapped_ranges(
                            &format!("0 {outside} 2000"),
                            2000,
                            1000,
                        )?);
                    }
                    probe::disjoint(&mut groups)
                },
                |id| {
                    reaped.borrow_mut().push(id);
                    if failed_reap == Some((u32::MAX - id) as usize) {
                        bail!("reap failed");
                    }
                    assert!(live.borrow_mut().remove(&id));
                    Ok(())
                },
            );
            if let Some(diagnostic) = if failed_reap.is_some() {
                Some("reap failed")
            } else if available < slots.max(2) as usize {
                Some("subordinate IDs exhausted")
            } else if overlap.is_some() {
                Some("share host IDs")
            } else {
                None
            } {
                assert!(result.unwrap_err().to_string().contains(diagnostic));
            } else {
                result?;
            }
            let count = available.min(slots.max(2) as usize) as u32;
            assert_eq!(
                *reaped.borrow(),
                (0..count)
                    .rev()
                    .map(|offset| u32::MAX - offset)
                    .collect::<Vec<_>>()
            );
            assert_eq!(live.borrow().len(), usize::from(failed_reap.is_some()));
        }
        Ok(())
    }

    #[test]
    fn rejects_bind_argument_injection() -> Result<()> {
        for path in [
            "relative",
            "/",
            "/quota//root",
            "/quota/../root",
            "/quota:Z",
            "/quota,exec",
            "/quota\n--privileged",
        ] {
            assert!(bind_path(Path::new(path)).is_err(), "{path}");
        }
        assert_eq!(bind_path(Path::new("/quota/0/root"))?, "/quota/0/root");
        Ok(())
    }

    #[test]
    fn rejects_layer_destination_traversal_and_options() {
        for name in ["", ".", "..", "/outside", "good:Z", "good,exec", "a/b"] {
            assert!(!layer_name(name), "{name}");
        }
        assert!(layer_name("meta-board_0.1+test"));
    }
}
