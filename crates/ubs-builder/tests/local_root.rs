// SPDX-License-Identifier: Apache-2.0
//! Persistent local build and terminal acceptance on Linux x86_64.
//!
//! Prepare `UBS_LEAP_PATCH_FIXTURE` using `fixtures/leap_patch/prepare.sh` as
//! for `leap_patch.rs`.
//! For rootless Podman, pull the pinned Leap image ahead of time. Use cgroup v2
//! with delegated CPU, memory and pids controllers and subordinate UID/GID ranges.
//! Set `UBS_LOCAL_PODMAN_ROOTS` to a capped, reflink-capable filesystem with
//! `baseline`, `working`, and `pristine` subdirectories writable by the calling
//! user and mounted `rw,exec,nosuid,nodev`. The cap must be visible via statvfs.
//! Podman must allow private proc, devpts and tmpfs mounts in a
//! rootless container's user namespace. Neither test uses an emulation fallback.
//!
//! Run the matching acceptance test by name with
//! `cargo test -p ubs-builder --test local_root <filter> -- --ignored --nocapture --test-threads=1`.
//! The plain service comparisons are `rpm_service_entry_matches_local` and
//! `native_debian::debian_service_entry_matches_local`. Allow room for two
//! native roots on the capped filesystem; see the Debian module for its inputs.
//! The `reproducibility` filter runs the four native package replays with
//! different host paths and source mtimes. Prepare each module's pinned
//! inputs and offline images, or use the individual module/test filter.
//! The replays exercise both native defaults and a fixed epoch supplied via
//! the local build policy. They check guest paths, native metadata and
//! installation evidence, not identical packages or signatures.
//! The project KVM acceptance runs separately as `--test local_root_kvm`.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

#[allow(dead_code)] // This test uses the shared lock, extraction and metadata, not Docker replay.
#[path = "fixtures/leap_patch/support.rs"]
mod fixture;
#[path = "local_root/native_alpine.rs"]
mod native_alpine;
#[path = "local_root/native_arch.rs"]
mod native_arch;
#[path = "local_root/native_debian.rs"]
mod native_debian;

use std::{
    borrow::Cow,
    collections::VecDeque,
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufReader, Read, Seek as _, Write},
    os::fd::OwnedFd,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use fixture::{ARCH, BOOTSTRAP, DISK, Fixture, IMAGE, LOCK, MEMORY, has_log_line, log_tail};
use prost::Message as _;
use sha2::{Digest, Sha256};
use tempfile::{TempDir, tempdir, tempdir_in};
use ubs_builder::{
    container,
    core::{TrustedProfile, debian_arch, recipe_format},
    driver::{Cancellation, RunRequest},
    kvm::BootPlan,
    local::{
        Backend, ContainerConnection, ContainerLaunch, ContainerLauncher, Dependency, FreshRoot,
        InputObject, InstallFlags, LocalBudget, LocalCancellation, LocalEvent, LocalProfile,
        LocalRun, PtyInput, PtyIo, PublicInputs, PublicOrigin, RootIdentity, Session, ShellExit,
        Source, VerifiedOutputs, WorkRoot, enter,
    },
};
use ubs_proto::builder::v1::{self, Blob, ExecutionProfile, IsolationClass, envelope::Body};

const PROFILE: &str = "leap16-local-root-fixture";
const PROJECT: &str = "openSUSE:Leap:16.0";
const LOCAL_ID: &str = "leap-patch-local";
// Match the first 65,536 IDs from `podman unshare`, including container root
// and the `nobody` ID used by the Leap filesystem.
const ID_MAP: &str = "0:0:65536";
const WALL: Duration = Duration::from_secs(240);
const TERMINAL_WALL: Duration = Duration::from_secs(45);
const REPLAY_SOURCE_MTIMES: [u64; 2] = [978_307_200, 1_009_843_200];
const REPLAY_EPOCH: u64 = 1_735_689_600;

// The upstream Wireshark RPM carries filecaps on dumpcap. Its preinstall
// scriptlet needs shadow's groupadd and its runtime libraries; dumpcap itself
// is only inspected, not executed. The inspection lock supplies getcap.
const FILECAPS_RPMS: &str = concat!(
    include_str!("fixtures/leap_patch/inspection-rpms.lock"),
    include_str!("fixtures/leap_patch/filecaps-rpms.lock"),
);
const FILECAPS_BUILD_PROBE: &str = r#"
caps=$(/usr/sbin/getcap /usr/bin/dumpcap)
printf '%s\n' "$caps"
test "$caps" = '/usr/bin/dumpcap cap_net_admin,cap_net_raw=ep' || exit 1
# The build user alone is not enough: check the container runner (PID 1), too.
for status in /proc/$$/status /proc/1/status; do
    gawk '
        /^Cap(Prm|Eff):/ {
            print FILENAME, $0
            if (!and(strtonum("0x" $2), lshift(1, 31))) clear++
        }
        END { exit (clear != 2) }
    ' "$status" || exit 1
done
"#;

#[derive(Clone, Copy, Debug)]
enum CheckCase {
    Fails,
    Skipped,
    Passes,
}

impl CheckCase {
    const ALL: [Self; 3] = [Self::Fails, Self::Skipped, Self::Passes];

    fn run(
        self,
        inputs: PublicInputs,
        profile: LocalProfile,
        budget: LocalBudget,
    ) -> Result<LocalRun> {
        let (snapshot, override_checks) = self.policy();
        LocalRun::new_with_checks(inputs, profile, budget, snapshot, override_checks)
    }

    fn policy(self) -> (Option<bool>, Option<bool>) {
        match self {
            Self::Fails => (Some(true), None),
            Self::Skipped => (Some(true), Some(false)),
            Self::Passes => (Some(false), Some(true)),
        }
    }

    fn status(self) -> &'static str {
        match self {
            Self::Fails | Self::Skipped => "42",
            Self::Passes => "0",
        }
    }

    fn verify(
        self,
        result: Result<VerifiedOutputs>,
        log: &[u8],
        marker: &str,
        artifacts: &[&str],
    ) -> Result<()> {
        assert_check_marker(log, marker, !matches!(self, Self::Skipped))?;
        if matches!(self, Self::Fails) {
            let error = result.expect_err("enabled recipe checks must stop the build");
            ensure!(
                format!("{error:#}").contains("OUTCOME_RECIPE_FAILURE"),
                "expected {marker} to fail the recipe, got {error:#}:\n{}",
                log_tail(log)
            );
        } else {
            let outputs =
                result.with_context(|| format!("{self:?} {marker}:\n{}", log_tail(log)))?;
            assert_artifacts(&outputs, artifacts)?;
        }
        Ok(())
    }
}

fn assert_check_marker(log: &[u8], marker: &str, expected: bool) -> Result<()> {
    ensure!(
        has_log_line(log, marker) == expected,
        "expected marker {marker} to be {}:\n{}",
        if expected { "present" } else { "absent" },
        log_tail(log)
    );
    Ok(())
}

fn assert_artifacts(outputs: &VerifiedOutputs, names: &[&str]) -> Result<()> {
    for name in names {
        let path = outputs.path().join(name);
        let metadata = path
            .metadata()
            .with_context(|| format!("missing verified artifact {name}"))?;
        ensure!(
            metadata.is_file() && metadata.len() > 0,
            "empty or invalid artifact {name}"
        );
    }
    Ok(())
}

fn source_bytes(name: &str, contents: &[u8]) -> Result<Source> {
    let mut file = tempfile::tempfile()?;
    file.write_all(contents)?;
    file.rewind()?;
    Ok(Source {
        name: name.into(),
        md5: None,
        object: InputObject {
            file,
            size_bytes: u64::try_from(contents.len())?,
            sha256: Sha256::digest(contents).into(),
        },
    })
}

fn relocate_sources(
    mut inputs: PublicInputs,
    directory: &Path,
    mtime: u64,
) -> Result<PublicInputs> {
    let timestamp = UNIX_EPOCH + Duration::from_secs(mtime);
    for source in &mut inputs.sources {
        let path = directory.join(&source.name);
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        source.object.file.rewind()?;
        let copied = io::copy(&mut source.object.file, &mut file)?;
        ensure!(
            copied == source.object.size_bytes,
            "wrong size for {path:?}"
        );
        file.set_modified(timestamp)?;
        ensure!(
            file.metadata()?.modified()? == timestamp,
            "source mtime did not change for {path:?}"
        );
        file.rewind()?;
        source.object.file = file;
    }
    Ok(inputs)
}

fn unix_seconds() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn assert_reproducibility(
    log: &[u8],
    format: &str,
    host_inputs: &Path,
    buildtime: Option<u64>,
) -> Result<()> {
    let log_text = String::from_utf8_lossy(log);
    let policy = format!("reproducibility policy=1 format={format} ");
    let entry = log_text
        .lines()
        .find_map(|line| line.strip_prefix(&policy))
        .with_context(|| {
            format!(
                "missing {format} reproducibility policy:\n{}",
                log_tail(log)
            )
        })?;
    let epoch = buildtime.map_or_else(
        || "epoch=missing".to_owned(),
        |epoch| format!("epoch={epoch}"),
    );
    for expected in [
        epoch.as_str(),
        if buildtime.is_some() {
            "source=explicit"
        } else {
            "source=missing"
        },
        "guest_workdir=/ubs-build",
        "path_mapping=disabled",
    ] {
        ensure!(
            entry
                .split_ascii_whitespace()
                .any(|field| field == expected),
            "missing {expected}: {policy}{entry}"
        );
    }
    ensure!(
        !log_text.contains(host_inputs.to_string_lossy().as_ref()),
        "{format} build log disclosed its host input path"
    );
    Ok(())
}

fn assert_native_build_date(artifact: &str, stamp: u64, started: u64, finished: u64) -> Result<()> {
    ensure!(
        (started..=finished).contains(&stamp),
        "{artifact}: native build timestamp {stamp} is outside {started}..={finished}"
    );
    eprintln!("{artifact}: native build timestamp {stamp} in {started}..={finished}");
    Ok(())
}

fn archive_metadata(reader: impl Read, name: &str) -> Result<String> {
    let mut archive = tar::Archive::new(reader);
    // APK v2 concatenates gzip streams for signature, control and payload.
    archive.set_ignore_zeros(true);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.file_name() == Some(OsStr::new(name)) {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            return Ok(text);
        }
    }
    bail!("missing native metadata {name}")
}

fn metadata_field<'a>(metadata: &'a str, field: &str) -> Result<&'a str> {
    metadata
        .lines()
        .filter_map(|line| line.split_once(" = "))
        .find_map(|(name, value)| (name == field).then_some(value))
        .with_context(|| format!("missing {field} in native metadata"))
}

fn budget(kvm: bool) -> LocalBudget {
    LocalBudget {
        cpu_millis: 2_000,
        memory_bytes: MEMORY + if kvm { 128 * 1024 * 1024 } else { 0 },
        disk_bytes: DISK,
        root_bytes: DISK + if kvm { 256 * 1024 * 1024 } else { 0 },
        jobs: 2,
        wall_timeout: WALL,
        handshake_timeout: Duration::from_secs(15),
        heartbeat_timeout: Duration::from_secs(30),
        log_idle_timeout: Duration::from_secs(90),
        max_log_bytes: 8 * 1024 * 1024,
        max_output_bytes: 32 * 1024 * 1024,
        max_output_files: 32,
    }
}

fn required_path(name: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(
        env::var_os(name).with_context(|| format!("set {name}"))?,
    ))
}

fn open_object(path: &Path, blob: &Blob) -> Result<InputObject> {
    let file =
        File::open(path).with_context(|| format!("open fixture object {}", path.display()))?;
    Ok(InputObject {
        file,
        size_bytes: blob.size_bytes,
        sha256: blob.sha256.as_slice().try_into()?,
    })
}

fn inputs(fixture: &mut Fixture, build_probe: &str) -> Result<PublicInputs> {
    let cache = required_path("UBS_LEAP_PATCH_FIXTURE")?;
    let source_dir = fixture.work.path().join("source");
    let recipe_path = source_dir.join("patch.spec");
    let mut recipe = None;
    let spec = fixture.spec(
        LOCAL_ID,
        ExecutionProfile {
            profile_id: PROFILE.into(),
            isolation: IsolationClass::Container.into(),
        },
        true,
        |original| {
            recipe = original.split_once("\n%build\n").map(|(before, build)| {
                format!(
                    "{before}\n%build\n{build_probe}printf '%s\\n' ubs-recipe-wrote-this > /ubs-build/local-root-marker\n{build}"
                )
            });
            Cow::Borrowed(original)
        },
    )?;
    let recipe = recipe.context("pinned patch recipe has no build section")?;
    fs::write(&recipe_path, &recipe)?;
    let input = spec.inputs.context("missing fixture inputs")?;
    let object = |id| {
        input
            .objects
            .iter()
            .find(|blob| blob.id == id)
            .context("missing fixture object")
    };
    let plan = input.install.context("missing fixture install plan")?;
    let preinstall = plan.preinstall.context("missing fixture preinstall list")?;
    let mut sources = Vec::new();
    for source in input.sources.context("missing fixture sources")?.entries {
        let object = if source.name == "patch.spec" {
            InputObject {
                file: File::open(&recipe_path)?,
                size_bytes: u64::try_from(recipe.len())?,
                sha256: Sha256::digest(recipe.as_bytes()).into(),
            }
        } else {
            open_object(&source_dir.join(&source.name), object(source.object_id)?)?
        };
        sources.push(Source {
            name: source.name,
            object,
            md5: None,
        });
    }
    let entries = input
        .dependencies
        .context("missing fixture dependencies")?
        .entries;
    let runscripts = plan
        .runscripts
        .map(|list| {
            list.object_ids
                .iter()
                .map(|id| {
                    entries
                        .iter()
                        .find(|dep| dep.object_id == *id)
                        .and_then(|dep| dep.nevra.as_ref())
                        .map(|nevra| nevra.name.clone())
                        .context("missing fixture runscripts dependency")
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    let mut dependencies = Vec::with_capacity(entries.len());
    for dep in entries {
        let nevra = dep.nevra.context("missing fixture NEVRA")?;
        let filename = dep
            .binary
            .as_ref()
            .context("missing fixture RPM filename")?;
        dependencies.push(Dependency {
            name: nevra.name,
            epoch: nevra.epoch,
            version: nevra.version,
            release: nevra.release,
            arch: nevra.arch,
            object: open_object(&cache.join(filename), object(dep.object_id)?)?,
            binary: dep.binary,
            hdrmd5: None,
            origin: PublicOrigin {
                project: Some(PROJECT.into()),
                repository: Some("standard".into()),
                package: None,
                architecture: Some(ARCH.into()),
            },
            flags: InstallFlags {
                preinstall: preinstall.object_ids.contains(&dep.object_id),
                ..InstallFlags::default()
            },
        });
    }
    Ok(PublicInputs {
        local_id: LOCAL_ID.into(),
        project: PROJECT.into(),
        repository: "standard".into(),
        package: "patch".into(),
        flavor: None,
        architecture: ARCH.into(),
        recipe: "patch.spec".into(),
        config: None,
        sources,
        dependencies,
        runscripts,
    })
}

fn checked(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    ensure!(status.success(), "{command:?} failed: {status}");
    Ok(())
}

fn podman_unshare() -> Command {
    let mut command = Command::new("podman");
    command.arg("unshare");
    command
}

struct OciRoot(TempDir);

impl OciRoot {
    fn new(mount: &Path) -> Result<Self> {
        let root = Self(tempdir_in(mount.canonicalize()?)?);
        fs::set_permissions(root.0.path(), fs::Permissions::from_mode(0o755))?;
        Ok(root)
    }
}

impl Drop for OciRoot {
    fn drop(&mut self) {
        // The snapshot includes files owned by subordinate IDs on the host.
        let _ = podman_unshare()
            .args(["rm", "-rf", "--"])
            .arg(self.0.path())
            .status();
    }
}

enum Root {
    Raw { path: PathBuf, file: File },
    Directory(OciRoot),
}

impl Root {
    fn raw(path: PathBuf) -> Result<Self> {
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self::Raw { path, file })
    }

    fn directory(mount: &Path) -> Result<Self> {
        Ok(Self::Directory(OciRoot::new(mount)?))
    }

    fn fresh(&self) -> FreshRoot<'_> {
        match self {
            Self::Raw { file, .. } => FreshRoot::raw(file),
            Self::Directory(root) => FreshRoot::directory(root.0.path()),
        }
    }

    fn work(&self, identity: RootIdentity) -> WorkRoot<'_> {
        match self {
            Self::Raw { file, .. } => WorkRoot::raw(file, identity),
            Self::Directory(root) => WorkRoot::directory(root.0.path(), identity),
        }
    }

    fn snapshot(&self, target: &Path) -> Result<Self> {
        match self {
            Self::Raw { path, .. } => {
                checked(
                    Command::new("cp")
                        .args(["--reflink=always", "--"])
                        .arg(path)
                        .arg(target),
                )?;
                let file = File::options().read(true).write(true).open(target)?;
                Ok(Self::Raw {
                    path: target.into(),
                    file,
                })
            }
            Self::Directory(root) => {
                let snapshot = OciRoot::new(target)?;
                checked(
                    podman_unshare()
                        .args(["cp", "-a", "--reflink=always", "--"])
                        .arg(root.0.path().join("."))
                        .arg(snapshot.0.path()),
                )?;
                Ok(Self::Directory(snapshot))
            }
        }
    }

    fn fingerprint(&self) -> Result<[u8; 32]> {
        match self {
            Self::Raw { path, .. } => fingerprint(File::open(path)?),
            Self::Directory(root) => {
                let mut tar = podman_unshare()
                    .args([
                        "tar",
                        "--format=pax",
                        "--sort=name",
                        "--numeric-owner",
                        "--xattrs",
                        "--xattrs-include=*",
                        "--pax-option=delete=atime,delete=ctime,exthdr.name=%d/PaxHeaders/%f",
                        "-cf",
                        "-",
                        "-C",
                    ])
                    .arg(root.0.path())
                    .arg(".")
                    .stdout(Stdio::piped())
                    .spawn()?;
                let digest = fingerprint(tar.stdout.take().context("snapshot tar stdout")?);
                let status = tar.wait()?;
                ensure!(status.success(), "could not fingerprint OCI root: {status}");
                digest
            }
        }
    }
}

fn fingerprint(mut reader: impl Read) -> Result<[u8; 32]> {
    let mut buffer = [0; 32 * 1024];
    let mut digest = Sha256::new();
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(digest.finalize().into());
        }
        digest.update(&buffer[..count]);
    }
}

struct Podman {
    runner: PathBuf,
    image: String,
}

const ROOT_SETUP: &str = r#"mount --make-rprivate /
mkdir -p /buildroot/proc /buildroot/run /buildroot/dev/pts /buildroot/dev/shm
mount -t proc -o ro,nosuid,nodev,noexec proc /buildroot/proc
mount -t devpts -o newinstance,ptmxmode=0666,mode=0620,nosuid,noexec devpts /buildroot/dev/pts
if ! test -L /buildroot/dev/ptmx; then ln -s pts/ptmx /buildroot/dev/ptmx; fi
mount -t tmpfs -o size=16m,mode=1777,nosuid,nodev,noexec tmpfs /buildroot/dev/shm
mount -t tmpfs -o size=16m,mode=0755,nosuid,nodev,noexec tmpfs /buildroot/run
exec /usr/bin/setpriv --bounding-set=-sys_admin,-setpcap /ubs-builder-runner "$@""#;

fn bind(command: &mut Command, source: &Path, destination: &str, options: &str) -> Result<()> {
    let source = source.to_str().context("non-UTF-8 Podman bind path")?;
    ensure!(
        !source.contains(':'),
        "unsupported Podman bind path {source}"
    );
    command.args(["--volume", &format!("{source}:{destination}:{options}")]);
    Ok(())
}

struct AttachedPodman {
    name: String,
    child: Child,
    reaped: bool,
}

impl AttachedPodman {
    fn remove(&mut self) -> Result<()> {
        // Stop the attach client first so it cannot complete a partial launch
        // after the explicit removal.
        let _ = self.child.kill();
        self.child.wait()?;
        let removed = checked(Command::new("timeout").args([
            "--kill-after=1s",
            "5s",
            "podman",
            "rm",
            "--force",
            "--ignore",
            &self.name,
        ]));
        self.reaped = true;
        removed
    }

    fn reap(mut self, clean: bool) -> Result<()> {
        if !clean {
            return self.remove();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait()? {
                ensure!(status.success(), "local runner exited with {status}");
                self.reaped = true;
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        bail!("Podman did not exit after the local operation completed")
    }
}

impl Drop for AttachedPodman {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.remove();
        }
    }
}

impl ContainerLauncher for Podman {
    fn launch(&mut self, request: ContainerLaunch<'_>) -> Result<ContainerConnection> {
        ensure!(
            request.objects.is_none() == (request.args[1] == "enter"),
            "only install and build may receive the object file"
        );
        let (input, output, attached) = self.attach(PodmanLaunch {
            args: request.args,
            root: request.root,
            objects: request.objects,
            offline_config: None,
            setfcap: request.setfcap,
            cpu: request.budget.cpu_millis,
            memory: request.budget.memory_bytes,
            run_id: request.run_id,
        })?;
        Ok(ContainerConnection::new(input, output, move |clean| {
            attached.reap(clean)
        }))
    }
}

struct PodmanLaunch<'a, A> {
    args: A,
    root: &'a Path,
    objects: Option<&'a Path>,
    offline_config: Option<&'a Path>,
    setfcap: bool,
    cpu: u64,
    memory: u64,
    run_id: &'a str,
}

impl Podman {
    fn attach(
        &self,
        request: PodmanLaunch<'_, impl IntoIterator<Item = impl AsRef<OsStr>>>,
    ) -> Result<(File, File, AttachedPodman)> {
        let cpu = request.cpu;
        let cpus = format!("{}.{:03}", cpu / 1000, cpu % 1000);
        let mut command = Command::new("podman");
        command.args([
            "run",
            "--rm",
            "--pull=never",
            "--interactive",
            "--name",
            request.run_id,
            "--hostname=ubs-local-root",
            "--network=none",
            "--no-hosts",
            "--pid=private",
            "--uidmap",
            ID_MAP,
            "--gidmap",
            ID_MAP,
            "--user=0:0",
            "--cgroupns=private",
            "--pids-limit=256",
            "--memory",
            &request.memory.to_string(),
            "--memory-swap",
            &request.memory.to_string(),
            "--cpus",
            &cpus,
            "--http-proxy=false",
            "--unsetenv-all",
            "--env=PATH=/usr/sbin:/usr/bin:/sbin:/bin",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--read-only-tmpfs=false",
            "--systemd=false",
            "--cap-drop=ALL",
        ]);
        for cap in [
            "CHOWN",
            "DAC_OVERRIDE",
            "FOWNER",
            "SETGID",
            "SETUID",
            "SYS_CHROOT",
            "KILL",
            "SYS_ADMIN",
            "SETPCAP",
        ] {
            command.args(["--cap-add", cap]);
        }
        if request.setfcap {
            command.arg("--cap-add=SETFCAP");
        }
        bind(
            &mut command,
            request.root,
            "/buildroot",
            "rw,exec,nosuid,nodev,private,z",
        )?;
        for device in ["null", "zero", "random", "urandom", "tty"] {
            let source = format!("/dev/{device}");
            bind(
                &mut command,
                Path::new(&source),
                &format!("/buildroot{source}"),
                "ro,dev,private",
            )?;
        }
        bind(
            &mut command,
            &self.runner,
            "/ubs-builder-runner",
            "ro,private,Z",
        )?;
        if let Some(objects) = request.objects {
            bind(&mut command, objects, "/objects", "ro,private,Z")?;
        }
        if let Some(config) = request.offline_config {
            for target in ["/etc/hosts", "/etc/hostname", "/etc/resolv.conf"] {
                bind(&mut command, config, target, "ro,private,Z")?;
            }
        }
        let child = command
            .args([
                "--entrypoint",
                "/usr/bin/sh",
                &self.image,
                "-ec",
                ROOT_SETUP,
                "launcher",
            ])
            .args(request.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut attached = AttachedPodman {
            name: request.run_id.into(),
            child,
            reaped: false,
        };
        let input = attached.child.stdin.take().context("Podman stdin")?;
        let output = attached.child.stdout.take().context("Podman stdout")?;
        Ok((
            File::from(OwnedFd::from(input)),
            File::from(OwnedFd::from(output)),
            attached,
        ))
    }
}

enum Harness<'a> {
    Kvm(&'a BootPlan),
    Oci(Podman),
}

impl Harness<'_> {
    fn backend(&mut self) -> Backend<'_> {
        match self {
            Self::Kvm(bundle) => Backend::Kvm(bundle),
            Self::Oci(launcher) => Backend::Container(launcher),
        }
    }

    fn observe<T>(
        &mut self,
        staging: &Path,
        run: impl FnOnce(Session<'_>) -> Result<T>,
    ) -> (Result<T>, Vec<u8>) {
        let mut log = Vec::new();
        let result = run(Session {
            backend: self.backend(),
            cancellation: &LocalCancellation::default(),
            events: &mut |event| {
                if let LocalEvent::Log(bytes) = event {
                    log.extend_from_slice(bytes);
                }
            },
            staging,
        });
        (result, log)
    }
}

fn service_start(
    inputs: &PublicInputs,
    profile: &TrustedProfile,
    budget: LocalBudget,
    run_id: &str,
    spool: &mut File,
) -> Result<v1::Start> {
    let format = recipe_format(&inputs.recipe).context("unsupported native fixture recipe")?;
    let mut objects = Vec::new();
    let mut offset = 0;
    let mut pack = |object: &InputObject| -> Result<u64> {
        let mut reader = &object.file;
        reader.rewind()?;
        ensure!(
            io::copy(&mut reader, spool)? == object.size_bytes,
            "fixture object size changed"
        );
        let id = u64::try_from(objects.len())? + 1;
        objects.push(Blob {
            id,
            disk_offset: offset,
            size_bytes: object.size_bytes,
            sha256: object.sha256.to_vec(),
        });
        offset += object.size_bytes;
        Ok(id)
    };
    let dependencies = inputs
        .dependencies
        .iter()
        .map(|dep| {
            let arch = dep.arch.as_deref().map(|arch| {
                let arch = if format == v1::RecipeFormat::Debian {
                    debian_arch(arch)
                } else {
                    arch
                };
                arch.to_owned()
            });
            let flags = &dep.flags;
            Ok(v1::Dependency {
                object_id: pack(&dep.object)?,
                nevra: Some(v1::Nevra {
                    name: dep.name.clone(),
                    epoch: dep.epoch.clone(),
                    version: dep.version.clone(),
                    release: dep.release.clone(),
                    arch,
                }),
                binary: dep.binary.clone(),
                hdrmd5: dep.hdrmd5.map(|hash| hash.to_vec()),
                origin: Some(v1::InputOrigin {
                    kind: v1::InputOriginKind::PublicObs.into(),
                    project: dep.origin.project.clone(),
                    repository: dep.origin.repository.clone(),
                    package: dep.origin.package.clone(),
                    repository_arch: dep.origin.architecture.clone(),
                    ..Default::default()
                }),
                flags: Some(v1::DependencyFlags {
                    preinstall: flags.preinstall.then_some(true),
                    vminstall: flags.vminstall.then_some(true),
                    noinstall: flags.noinstall.then_some(true),
                    installonly: flags.installonly.then_some(true),
                    notmeta: flags.notmeta.then_some(true),
                    ..Default::default()
                }),
                ..Default::default()
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let runscripts = inputs
        .runscripts
        .as_ref()
        .map(|names| {
            names
                .iter()
                .map(|name| {
                    dependencies
                        .iter()
                        .find(|dep| dep.nevra.as_ref().is_some_and(|nevra| nevra.name == *name))
                        .map(|dep| dep.object_id)
                        .with_context(|| format!("missing runscripts fixture dependency {name}"))
                })
                .collect::<Result<_>>()
                .map(|object_ids| v1::BootstrapList { object_ids })
        })
        .transpose()?;
    let config = inputs.config.as_ref().map(&mut pack).transpose()?;
    let sources = inputs
        .sources
        .iter()
        .map(|source| {
            Ok(v1::Source {
                object_id: pack(&source.object)?,
                name: source.name.clone(),
                md5: source.md5.map(|hash| hash.to_vec()),
                origin: None,
            })
        })
        .collect::<Result<_>>()?;
    let spec = v1::BuildSpec {
        run_id: run_id.into(),
        identity: Some(v1::build_spec::Identity::Server(v1::ServerIdentity {
            job_id: 1,
            attempt: 1,
            lease_generation: 1,
            lane: v1::BuildLane::Primary.into(),
        })),
        target: Some(v1::BuildTarget {
            project: inputs.project.clone(),
            repository: inputs.repository.clone(),
            package: inputs.package.clone(),
            flavor: inputs.flavor.clone(),
        }),
        build_arch: inputs.architecture.clone(),
        target_arch: inputs.architecture.clone(),
        format: format.into(),
        recipe: inputs.recipe.clone(),
        inputs: Some(v1::BuildInputs {
            sources: Some(v1::SourceList { entries: sources }),
            expanded_config_object_id: config,
            dependencies: Some(v1::DependencyList {
                entries: dependencies,
            }),
            install: Some(v1::InstallPlan {
                order_basis: v1::InstallOrderBasis::PackageMetadata.into(),
                bootstrap_profile: Some(v1::BootstrapProfile {
                    profile_id: profile.bootstrap_id.clone(),
                    sha256: profile.bootstrap_sha256.to_vec(),
                }),
                runscripts,
                ..Default::default()
            }),
            objects,
            ..Default::default()
        }),
        checks: Some(v1::CheckPolicy {
            recipe_checks: Some(true),
            ..Default::default()
        }),
        profile: Some(ExecutionProfile {
            profile_id: profile.id.clone(),
            isolation: profile.isolation.into(),
        }),
        limits: Some(v1::BuildLimits {
            budget: Some(v1::build_limits::Budget::StaticBudget(v1::StaticBudget {
                cpu_limit_millis: budget.cpu_millis,
                disk_bytes: budget.disk_bytes,
                memory_bytes: budget.memory_bytes,
                jobs: budget.jobs,
            })),
            wall_timeout_ms: budget.wall_timeout.as_millis().try_into()?,
            log_idle_timeout_ms: budget.log_idle_timeout.as_millis().try_into()?,
            max_log_bytes: budget.max_log_bytes,
            max_output_bytes: budget.max_output_bytes,
            max_output_files: budget.max_output_files,
            handshake_timeout_ms: budget.handshake_timeout.as_millis().try_into()?,
            heartbeat_timeout_ms: budget.heartbeat_timeout.as_millis().try_into()?,
        }),
        required_features: vec!["input-v1".into()],
        ..Default::default()
    }
    .encode_to_vec();
    Ok(v1::Start {
        spec_sha256: Sha256::digest(&spec).to_vec(),
        spec,
    })
}

#[derive(Default)]
struct NativeTrace {
    log: Vec<u8>,
    phases: Vec<&'static str>,
}

impl NativeTrace {
    fn local(&mut self, event: LocalEvent<'_>) {
        match event {
            LocalEvent::Log(bytes) => self.log.extend_from_slice(bytes),
            LocalEvent::PhaseEnded(phase) => self.phases.push(phase),
            LocalEvent::PhaseStarted(_) => {}
        }
    }
}

struct NativeComparison {
    local: VerifiedOutputs,
    service: TempDir,
    local_root: OciRoot,
    service_root: OciRoot,
    logs: [Vec<u8>; 2],
}

fn compare_native(
    harness: &mut Harness<'_>,
    staging: &Path,
    mounts: &Path,
    (local_profile, service_profile): (LocalProfile, TrustedProfile),
    budget: LocalBudget,
    inputs: PublicInputs,
) -> Result<NativeComparison> {
    // Keep the bound object file separate from the unmounted verification staging.
    let mut spool = tempfile::NamedTempFile::new()?;
    let run_id = format!(
        "native-service-{}",
        spool
            .path()
            .file_name()
            .context("object spool name")?
            .to_string_lossy()
    );
    let start = service_start(
        &inputs,
        &service_profile,
        budget,
        &run_id,
        spool.as_file_mut(),
    )?;
    let object_path = spool.into_temp_path();
    let objects = File::open(&object_path)?;

    let run = LocalRun::new(inputs, local_profile, budget)?;
    let baseline = OciRoot::new(mounts)?;
    let local_root = OciRoot::new(mounts)?;
    let mut install = NativeTrace::default();
    let mut local = NativeTrace::default();
    let identity = run
        .install(
            FreshRoot::directory(baseline.0.path()),
            Session {
                backend: harness.backend(),
                cancellation: &LocalCancellation::default(),
                events: &mut |event| install.local(event),
                staging,
            },
        )
        .with_context(|| format!("local install:\n{}", log_tail(&install.log)))?
        .identity();
    checked(
        podman_unshare()
            .args(["cp", "-a", "--reflink=auto", "--"])
            .arg(baseline.0.path().join("."))
            .arg(local_root.0.path()),
    )?;
    drop(baseline);
    let local_outputs = run
        .build(
            WorkRoot::directory(local_root.0.path(), identity),
            Session {
                backend: harness.backend(),
                cancellation: &LocalCancellation::default(),
                events: &mut |event| local.local(event),
                staging,
            },
        )
        .with_context(|| format!("local build:\n{}", log_tail(&local.log)))?;

    let Harness::Oci(launcher) = harness else {
        bail!("service comparison requires the rootless Podman harness");
    };
    let service_root = OciRoot::new(mounts)?;
    let offline_config = tempfile::NamedTempFile::new()?;
    let cancellation = Cancellation::default();
    let mut service = NativeTrace::default();
    let result = container::execute_container(
        RunRequest {
            run_id: &run_id,
            start,
            objects: &objects,
            profile: &service_profile,
            staging,
            cancellation: &cancellation,
        },
        |launch| {
            let fd = launch.objects.metadata()?;
            let path = fs::metadata(&object_path)?;
            ensure!(
                (fd.dev(), fd.ino()) == (path.dev(), path.ino()),
                "read-only bind must name the supplied object inode"
            );
            let (input, output, attached) = launcher.attach(PodmanLaunch {
                args: launch.args,
                root: service_root.0.path(),
                objects: Some(&object_path),
                offline_config: Some(offline_config.path()),
                setfcap: true,
                cpu: launch.budget.cpu_limit_millis,
                memory: launch.budget.memory_bytes,
                run_id: launch.run_id,
            })?;
            Ok(container::ContainerConnection::new(
                input,
                output,
                move |clean| attached.reap(clean),
            ))
        },
        |event| match event {
            Body::Log(chunk) => service.log.extend_from_slice(&chunk.data),
            Body::PhaseEnded(phase) => service.phases.push(phase.phase().as_str_name()),
            _ => {}
        },
    )
    .with_context(|| format!("plain service:\n{}", log_tail(&service.log)))?;
    assert_eq!(
        result.report.outcome(),
        v1::Outcome::Success,
        "plain service failed:\n{}",
        log_tail(&service.log)
    );

    // The worker owns the XML files. At the builder boundary compare the
    // completed phases that feed statistics, not durations of independent builds.
    assert_eq!(
        local.phases.first(),
        Some(&v1::Phase::Prepare.as_str_name())
    );
    let phases: Vec<_> = install
        .phases
        .into_iter()
        .chain(local.phases.into_iter().skip(1)) // a local build has its own Prepare
        .collect();
    assert_eq!(
        service.phases,
        [
            v1::Phase::Prepare,
            v1::Phase::Bootstrap,
            v1::Phase::Install,
            v1::Phase::Build,
            v1::Phase::Check,
            v1::Phase::Collect,
            v1::Phase::Finish,
        ]
        .map(|phase| phase.as_str_name())
    );
    assert_eq!(phases, service.phases);
    let sample = result
        .report
        .observations
        .last()
        .context("missing final service resource observation")?;
    assert_eq!(sample.kind(), v1::SampleKind::Final);
    assert_eq!(sample.provenance(), v1::SampleProvenance::Guest);
    assert!(sample.elapsed_millis.is_some_and(|ms| ms > 0));
    assert!(
        sample
            .root_used_peak_bytes
            .is_some_and(|bytes| bytes > 0 && bytes <= budget.disk_bytes)
    );
    assert!(sample.memory_peak_bytes.is_none_or(|bytes| bytes > 0));

    let service_outputs = result
        .artifacts
        .context("missing verified service artifacts")?;
    let inventory = |path: &Path| -> Result<Vec<OsString>> {
        let mut entries = fs::read_dir(path)?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<Vec<_>>>()?;
        entries.sort_unstable();
        Ok(entries)
    };
    assert_eq!(
        inventory(local_outputs.path())?,
        inventory(service_outputs.path())?
    );
    for name in ["_buildenv", "_statistics"] {
        assert!(!service_outputs.path().join(name).exists());
    }
    Ok(NativeComparison {
        local: local_outputs,
        service: service_outputs,
        local_root,
        service_root,
        logs: [local.log, service.log],
    })
}

fn inspect_offline(image: &str, binds: &[(&Path, &str)], script: &str) -> Result<Vec<u8>> {
    let mut command = Command::new("timeout");
    command.args([
        "--kill-after=5s",
        "45s",
        "podman",
        "run",
        "--rm",
        "--pull=never",
        "--network=none",
        "--entrypoint",
        "/bin/sh",
    ]);
    for &(path, target) in binds {
        bind(&mut command, path, target, "ro,private,Z")?;
    }
    let output = command.args([image, "-ec", script]).output()?;
    ensure!(
        output.status.success(),
        "offline inspection failed ({}):\n{}\n{}",
        output.status,
        log_tail(&output.stdout),
        log_tail(&output.stderr)
    );
    Ok(output.stdout)
}

#[derive(Clone, Copy)]
enum TerminalAction {
    Bytes(&'static [u8]),
    Resize,
    Disconnect,
    Cancel,
}

struct Script<'a> {
    steps: VecDeque<(&'static [u8], TerminalAction)>,
    output: Vec<u8>,
    cancellation: &'a LocalCancellation,
}

impl PtyIo for Script<'_> {
    fn try_read(&mut self, buf: &mut [u8]) -> io::Result<PtyInput> {
        let Some(&(ready, action)) = self.steps.front() else {
            return Err(io::ErrorKind::WouldBlock.into());
        };
        if !ready.is_empty() && !self.output.windows(ready.len()).any(|bytes| bytes == ready) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.steps.pop_front();
        match action {
            TerminalAction::Bytes(bytes) => {
                let count = bytes.len().min(buf.len());
                buf[..count].copy_from_slice(&bytes[..count]);
                if count < bytes.len() {
                    self.steps
                        .push_front((b"", TerminalAction::Bytes(&bytes[count..])));
                }
                Ok(PtyInput::Data(count))
            }
            TerminalAction::Resize => Ok(PtyInput::Resize { rows: 31, cols: 93 }),
            TerminalAction::Disconnect => Ok(PtyInput::Disconnect),
            TerminalAction::Cancel => {
                self.cancellation.cancel();
                Err(io::ErrorKind::WouldBlock.into())
            }
        }
    }

    fn try_write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.write(buf)
    }
}

const PROBE: &[u8] = br#"if test "$(id -u)" = 399 && test "$(id -g)" = 399 && test -t 0 && test -t 1 && test "$(stty size)" = '31 93' && test ! -e /objects && test ! -e /ubs-builder-runner && awk '/^CapEff:/ { good = ($2 ~ /^0+$/) } END { exit !good }' /proc/self/status && awk -F: 'NR > 2 && $1 !~ /^[[:space:]]*lo$/ {exit 1}' /proc/net/dev && grep -Fxq ubs-recipe-wrote-this /ubs-build/local-root-marker; then printf '%s%s\n' UBS_ PROBE_OK; else exit 91; fi
"#;
const INTERRUPT: &[u8] = br#"sh -c 'trap "printf \"%s%s\\n\" UBS_ INTERRUPTED; exit 73" INT; printf "%s%s\n" UBS_ FOREGROUND_READY; while :; do sleep 60; done'
"#;
const WAIT: &[u8] = br#"printf '%s%s\n' UBS_ WAITING; sleep 180
"#;

fn terminal(
    harness: &mut Harness<'_>,
    root: WorkRoot<'_>,
    profile: &LocalProfile,
    mut budget: LocalBudget,
    staging: &Path,
    steps: impl IntoIterator<Item = (&'static [u8], TerminalAction)>,
) -> Result<(ShellExit, Vec<u8>)> {
    budget.wall_timeout = TERMINAL_WALL;
    let cancellation = LocalCancellation::default();
    let mut script = Script {
        steps: steps.into_iter().collect(),
        output: Vec::new(),
        cancellation: &cancellation,
    };
    let result = enter(
        root,
        profile.clone(),
        budget,
        Session {
            backend: harness.backend(),
            cancellation: &cancellation,
            events: &mut |_| {},
            staging,
        },
        &mut script,
    );
    let status = result
        .with_context(|| format!("local terminal transcript:\n{}", log_tail(&script.output)))?;
    Ok((status, script.output))
}

enum ReplayBackend {
    Kvm {
        agent: Vec<u8>,
        rpms: Vec<PathBuf>,
    },
    Oci {
        launcher: Podman,
        profile: LocalProfile,
    },
}

fn replay(
    backend: ReplayBackend,
    budget: LocalBudget,
    baseline: Root,
    working: &Path,
    pristine: &Path,
) -> Result<()> {
    let staging = tempdir()?;
    let (extra_rpms, build_probe) = if matches!(backend, ReplayBackend::Oci { .. }) {
        (FILECAPS_RPMS, FILECAPS_BUILD_PROBE)
    } else {
        ("", "")
    };
    let mut fixture = Fixture::prepare_with_extra_rpms(false, extra_rpms)?;
    let mut public_inputs = inputs(&mut fixture, build_probe)?;
    let plan;
    let (mut harness, profile, mut run, kvm_inputs) = match backend {
        ReplayBackend::Kvm { agent, rpms } => {
            for rpm in &rpms {
                add_project_rpm(&mut public_inputs, rpm)?;
            }
            let (run, selected) = LocalRun::new_kvm(
                public_inputs,
                budget,
                staging.path(),
                &LocalCancellation::default(),
                &agent,
            )?;
            plan = selected;
            (
                Harness::Kvm(&plan),
                LocalProfile::kvm(&plan),
                run,
                Some((agent, rpms)),
            )
        }
        ReplayBackend::Oci { launcher, profile } => {
            let run = LocalRun::new(public_inputs, profile.clone(), budget)?;
            (Harness::Oci(launcher), profile, run, None)
        }
    };
    let mut log = Vec::new();
    let clean = run.install(
        baseline.fresh(),
        Session {
            backend: harness.backend(),
            cancellation: &LocalCancellation::default(),
            events: &mut |event| {
                if let LocalEvent::Log(bytes) = event {
                    log.extend_from_slice(bytes);
                }
            },
            staging: staging.path(),
        },
    );
    let identity = clean
        .with_context(|| format!("install Leap root:\n{}", log_tail(&log)))?
        .identity();
    let original = baseline.fingerprint()?;
    for case in CheckCase::ALL {
        const PACKAGE: &str = "ubs-recipe-check";
        const SPEC: &str = "ubs-recipe-check.spec";
        let recipe = include_str!("fixtures/recipe_checks/ubs-recipe-check.spec")
            .replace("@CHECK_STATUS@", case.status());
        let mut input = inputs(&mut fixture, "")?;
        input.package = PACKAGE.into();
        input.recipe = SPEC.into();
        input.sources = vec![source_bytes(SPEC, recipe.as_bytes())?];
        let check = if let Some((agent, rpms)) = &kvm_inputs {
            for rpm in rpms {
                add_project_rpm(&mut input, rpm)?;
            }
            let (snapshot, override_checks) = case.policy();
            let (check, _) = LocalRun::new_kvm_with_checks(
                input,
                budget,
                staging.path(),
                &LocalCancellation::default(),
                agent,
                snapshot,
                override_checks,
            )?;
            check
        } else {
            case.run(input, profile.clone(), budget)?
        };
        // Directory snapshots use unique subdirectories; raw snapshots need a
        // distinct filename on the same reflink-capable filesystem.
        let raw_probe = match &baseline {
            Root::Raw { .. } => Some(tempdir_in(working.parent().context("raw root parent")?)?),
            Root::Directory(_) => None,
        };
        let raw_path = raw_probe.as_ref().map(|dir| dir.path().join("check.raw"));
        let probe = baseline.snapshot(raw_path.as_deref().unwrap_or(working))?;
        let (result, log) = harness.observe(staging.path(), |session| {
            check.build(probe.work(identity), session)
        });
        case.verify(
            result,
            &log,
            "ubs-rpm-recipe-check-ran",
            &[
                "ubs-recipe-check-1-1.noarch.rpm",
                "ubs-recipe-check-1-1.src.rpm",
            ],
        )?;
    }
    let working = baseline.snapshot(working)?;
    let pristine = baseline.snapshot(pristine)?;
    log.clear();
    let outputs = run.build(
        working.work(identity),
        Session {
            backend: harness.backend(),
            cancellation: &LocalCancellation::default(),
            events: &mut |event| {
                if let LocalEvent::Log(bytes) = event {
                    log.extend_from_slice(bytes);
                }
            },
            staging: staging.path(),
        },
    );
    let outputs = outputs.with_context(|| format!("build Leap patch:\n{}", log_tail(&log)))?;
    ensure!(
        has_log_line(&log, "# TOTAL: 45") && has_log_line(&log, "# FAIL:  0"),
        "pinned patch tests did not pass:\n{}",
        log_tail(&log)
    );
    for filename in [&fixture.binary, &fixture.source_rpm] {
        ensure!(
            outputs.path().join(filename).is_file(),
            "missing verified RPM {filename}"
        );
    }
    assert_eq!(
        baseline.fingerprint()?,
        original,
        "building the work copy changed the installed baseline"
    );
    assert_eq!(
        pristine.fingerprint()?,
        original,
        "building a sibling changed a pristine snapshot"
    );
    drop(outputs);
    let frozen;
    let reselected;
    if let (Some((agent, _)), Harness::Kvm(plan)) = (kvm_inputs, &harness) {
        frozen = tempdir()?;
        run.persist_kvm_inputs(frozen.path())?;
        reselected = ubs_builder::local::load_kvm_boot(
            frozen.path(),
            &LocalCancellation::default(),
            &agent,
        )?;
        assert_eq!(plan.identity(), reselected.identity());
        harness = Harness::Kvm(&reselected);
    }
    drop(run);
    fixture.work.close()?;
    ensure!(
        fs::read_dir(staging.path())?.next().is_none(),
        "build left staged objects behind"
    );

    let (result, transcript) = terminal(
        &mut harness,
        working.work(identity),
        &profile,
        budget,
        staging.path(),
        [
            (b"" as &[u8], TerminalAction::Resize),
            (b"", TerminalAction::Bytes(PROBE)),
            (b"UBS_PROBE_OK", TerminalAction::Bytes(INTERRUPT)),
            (b"UBS_FOREGROUND_READY", TerminalAction::Bytes(b"\x03")),
            (
                b"UBS_INTERRUPTED",
                TerminalAction::Bytes(b"if test \"$?\" = 73; then exit 27; else exit 92; fi\n"),
            ),
        ],
    )?;
    assert_eq!(
        result,
        ShellExit::Code(27),
        "working root did not preserve build state, terminal isolation or Ctrl-C status:\n{}",
        log_tail(&transcript)
    );

    let (result, transcript) = terminal(
        &mut harness,
        pristine.work(identity),
        &profile,
        budget,
        staging.path(),
        [(
            b"" as &[u8],
            TerminalAction::Bytes(b"test ! -e /ubs-build/local-root-marker && exit 0; exit 93\n"),
        )],
    )?;
    assert_eq!(
        result,
        ShellExit::Code(0),
        "a separate pristine snapshot sees the build marker:\n{}",
        log_tail(&transcript)
    );

    for (action, message) in [
        (TerminalAction::Disconnect, "disconnected"),
        (TerminalAction::Cancel, "cancel"),
    ] {
        let error = terminal(
            &mut harness,
            working.work(identity),
            &profile,
            budget,
            staging.path(),
            [
                (b"" as &[u8], TerminalAction::Bytes(WAIT)),
                (b"UBS_WAITING", action),
            ],
        )
        .expect_err("an abandoned terminal must not report success");
        ensure!(
            format!("{error:#}").contains(message),
            "wrong terminal failure: {error:#}"
        );
    }
    assert_eq!(
        baseline.fingerprint()?,
        original,
        "entering a work copy changed the installed baseline"
    );
    Ok(())
}

// Called by the extractor-aware local_root_kvm test executable.
#[allow(dead_code)]
pub(crate) fn local_kvm_build_and_reenter() -> Result<()> {
    let agent = fs::read(required_path("UBS_LOCAL_KVM_TEST_AGENT")?)?;
    let paths =
        env::var_os("UBS_LOCAL_KVM_PROJECT_RPMS").context("set UBS_LOCAL_KVM_PROJECT_RPMS")?;
    let rpms = env::split_paths(&paths).collect();
    ubs_builder::kvm::check_host()?;
    let images = tempdir_in(required_path("UBS_LOCAL_KVM_REFLINK_DIR")?)?;
    replay(
        ReplayBackend::Kvm { agent, rpms },
        budget(true),
        Root::raw(images.path().join("baseline.raw"))?,
        &images.path().join("working.raw"),
        &images.path().join("pristine.raw"),
    )
}

fn add_project_rpm(inputs: &mut PublicInputs, path: &Path) -> Result<()> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let metadata = rpm::PackageMetadata::parse(&mut BufReader::new(&file))?;
    let name = metadata.get_name()?;
    let size_bytes = file.metadata()?.len();
    let sha256 = fingerprint(File::open(path)?)?;
    if let Some(existing) = inputs.dependencies.iter_mut().find(|dep| dep.name == name) {
        ensure!(
            existing.object.sha256 == sha256,
            "project RPM {name} differs from the locked Leap fixture"
        );
        existing.flags.vminstall = true;
        return Ok(());
    }
    let epoch = match metadata.get_epoch() {
        Ok(epoch) => Some(epoch.to_string()),
        Err(rpm::Error::TagNotFound(_)) => None,
        Err(error) => return Err(error.into()),
    };
    inputs.dependencies.push(Dependency {
        name: name.into(),
        epoch,
        version: Some(metadata.get_version()?.into()),
        release: Some(metadata.get_release()?.into()),
        arch: Some(metadata.get_arch()?.into()),
        binary: Some(
            path.file_name()
                .and_then(|name| name.to_str())
                .context("invalid project RPM file name")?
                .into(),
        ),
        hdrmd5: None,
        origin: PublicOrigin {
            project: Some(PROJECT.into()),
            repository: Some("standard".into()),
            package: None,
            architecture: Some(ARCH.into()),
        },
        flags: InstallFlags {
            vminstall: true,
            ..InstallFlags::default()
        },
        object: InputObject {
            file,
            size_bytes,
            sha256,
        },
    });
    Ok(())
}

#[test]
#[ignore = "requires rootless Podman with cgroup v2, capped reflink roots and the locked Leap RPMs"]
fn local_podman_build_and_reenter() -> Result<()> {
    ensure!(
        !rustix::process::geteuid().is_root(),
        "run this fixture as the rootless Podman user"
    );
    let mounts = required_path("UBS_LOCAL_PODMAN_ROOTS")?;
    let capacity = rustix::fs::statvfs(&mounts)?;
    let bytes = capacity
        .f_blocks
        .checked_mul(capacity.f_frsize)
        .context("Podman root capacity overflow")?;
    ensure!(
        bytes >= DISK,
        "Podman fixture needs at least 1 GiB of root capacity"
    );
    let budget = LocalBudget {
        disk_bytes: bytes,
        root_bytes: bytes,
        ..budget(false)
    };
    let runner = tempdir()?;
    let runner_path = runner.path().join("runner");
    fs::copy(env!("CARGO_BIN_EXE_ubs-builder-runner"), &runner_path)?;
    let mapping = podman_unshare()
        .args(["cat", "/proc/self/uid_map", "/proc/self/gid_map"])
        .output()?;
    ensure!(
        mapping.status.success(),
        "could not read Podman UID/GID maps: {}",
        String::from_utf8_lossy(&mapping.stderr)
    );
    replay(
        ReplayBackend::Oci {
            launcher: Podman {
                runner: runner_path,
                image: IMAGE.into(),
            },
            profile: container_profile(&mapping.stdout),
        },
        budget,
        Root::directory(&mounts.join("baseline"))?,
        &mounts.join("working"),
        &mounts.join("pristine"),
    )
}

fn container_profile(mapping: &[u8]) -> LocalProfile {
    let mut fingerprint = Sha256::new();
    fingerprint.update(IMAGE);
    fingerprint.update([0]);
    fingerprint.update(ID_MAP);
    fingerprint.update([0]);
    fingerprint.update(mapping);
    LocalProfile::container(
        PROFILE.into(),
        BOOTSTRAP.into(),
        Sha256::digest(LOCK).into(),
        ARCH.into(),
        fingerprint.finalize().into(),
    )
}

struct LeapPatchSetup {
    mounts: PathBuf,
    budget: LocalBudget,
    profile: LocalProfile,
    staging: TempDir,
    harness: Harness<'static>,
}

fn leap_patch_setup() -> Result<LeapPatchSetup> {
    ensure!(
        !rustix::process::geteuid().is_root(),
        "run this fixture as the rootless Podman user"
    );
    let mounts = required_path("UBS_LOCAL_PODMAN_ROOTS")?;
    let cap = rustix::fs::statvfs(&mounts)?;
    let bytes = cap
        .f_blocks
        .checked_mul(cap.f_frsize)
        .context("root size overflow")?;
    ensure!(bytes >= DISK, "Leap fixture requires at least 1 GiB");
    let staging = tempdir()?;
    let runner_path = staging.path().join("runner");
    fs::copy(env!("CARGO_BIN_EXE_ubs-builder-runner"), &runner_path)?;
    let mapping = podman_unshare()
        .args(["cat", "/proc/self/uid_map", "/proc/self/gid_map"])
        .output()?;
    ensure!(
        mapping.status.success(),
        "could not read Podman UID/GID maps: {}",
        String::from_utf8_lossy(&mapping.stderr)
    );
    Ok(LeapPatchSetup {
        mounts,
        budget: LocalBudget {
            disk_bytes: bytes,
            root_bytes: bytes,
            ..budget(false)
        },
        profile: container_profile(&mapping.stdout),
        staging,
        harness: Harness::Oci(Podman {
            runner: runner_path,
            image: IMAGE.into(),
        }),
    })
}

#[test]
#[ignore = "requires rootless Podman, capped reflink roots, and the pinned Leap patch fixture"]
fn reproducibility_rpm_patch_on_fresh_roots() -> Result<()> {
    use ubs_builder::local::LocalBuildPolicy;

    let LeapPatchSetup {
        mounts,
        budget,
        profile,
        staging: _runner_dir,
        mut harness,
    } = leap_patch_setup()?;
    let mut fixture = Fixture::prepare(false)?;
    // Keep one native-default run and replay the same explicit epoch on
    // independently installed roots with different host input paths and mtimes.
    let mut previous_payload_headers = None;
    for (buildtime, mtime) in [
        (None, REPLAY_SOURCE_MTIMES[0]),
        (Some(REPLAY_EPOCH), REPLAY_SOURCE_MTIMES[0]),
        (Some(REPLAY_EPOCH), REPLAY_SOURCE_MTIMES[1]),
    ] {
        let attempt = tempdir()?;
        let mut input = inputs(&mut fixture, "")?;
        let source = input
            .sources
            .iter_mut()
            .find(|s| s.name == "patch.spec")
            .context("missing patch.spec")?;
        let mut recipe = String::new();
        source.object.file.read_to_string(&mut recipe)?;
        let recipe = recipe.replacen(
            "\n%build\n",
            r#"
%build
cat > ubs-path-probe.c <<'EOF'
extern int puts(const char *);
int main(void) { puts("ubs-file-probe=" __FILE__); }
EOF
gcc -g "-ffile-prefix-map=$PWD=/usr/src/ubs-replay" "$PWD/ubs-path-probe.c" -o ubs-path-probe
./ubs-path-probe
rm ubs-path-probe ubs-path-probe.c
"#,
            1,
        );
        *source = source_bytes("patch.spec", recipe.as_bytes())?;
        let run = LocalRun::new_with_policy(
            relocate_sources(input, attempt.path(), mtime)?,
            profile.clone(),
            budget,
            LocalBuildPolicy {
                buildtime,
                ..LocalBuildPolicy::default()
            },
        )?;
        let baseline = Root::directory(&mounts.join("baseline"))?;
        let (installed, log) = harness.observe(attempt.path(), |session| {
            run.install(baseline.fresh(), session)
        });
        let identity = installed
            .with_context(|| format!("install Leap root for mtime {mtime}:\n{}", log_tail(&log)))?
            .identity();
        let working = baseline.snapshot(&mounts.join("working"))?;
        let started = unix_seconds()?;
        let (built, log) = harness.observe(attempt.path(), |session| {
            run.build(working.work(identity), session)
        });
        let finished = unix_seconds()?;
        let outputs = built
            .with_context(|| format!("build Leap patch for mtime {mtime}:\n{}", log_tail(&log)))?;
        assert_reproducibility(&log, "rpm", attempt.path(), buildtime)?;
        assert_check_marker(
            &log,
            "ubs-file-probe=/usr/src/ubs-replay/ubs-path-probe.c",
            true,
        )?;
        assert_check_marker(&log, "# TOTAL: 45", true)?;
        assert_check_marker(&log, "# FAIL:  0", true)?;
        ensure!(
            String::from_utf8_lossy(&log)
                .contains(&format!("Wrote: /ubs-build/SRPMS/{}", fixture.source_rpm)),
            "rpmbuild did not write its source RPM under the guest prefix:\n{}",
            log_tail(&log)
        );
        assert_artifacts(&outputs, &[&fixture.binary, &fixture.source_rpm])?;
        let dates = inspect_offline(
            IMAGE,
            &[
                (&outputs.path().join(&fixture.binary), "/patch.rpm"),
                (&outputs.path().join(&fixture.source_rpm), "/patch.src.rpm"),
            ],
            r#"
            test "$(rpm -qp --qf '%{NAME} %{VERSION} %{RELEASE} %{ARCH}' /patch.rpm)" = 'patch 2.7.6 160000.5.1 x86_64'
            test "$(rpm -qp --qf '%{NAME} %{VERSION} %{RELEASE} %{SOURCEPACKAGE}' /patch.src.rpm)" = 'patch 2.7.6 160000.5.1 1'
            if rpm -q patch >&2; then exit 1; fi
            rpm -i /patch.rpm >&2
            rpm -V patch >&2
            printf 'old\n' >/tmp/value
            printf '%s\n' '--- /tmp/value' '+++ /tmp/value' '@@ -1 +1 @@' '-old' '+new' |
                /usr/bin/patch /tmp/value >&2
            grep -Fxq new /tmp/value
            rpm -qp --qf '%{BUILDTIME} %{BUILDHOST} %{PAYLOADFORMAT} %{PAYLOADCOMPRESSOR}\n' /patch.rpm /patch.src.rpm
            "#,
        )?;
        let dates: Vec<_> = std::str::from_utf8(&dates)?.lines().collect();
        let [binary, source] = dates.as_slice() else {
            bail!("expected timestamps from both RPMs, got {dates:?}");
        };
        let mut compressors = [""; 2];
        for (index, (artifact, header)) in
            [(&fixture.binary, binary), (&fixture.source_rpm, source)]
                .into_iter()
                .enumerate()
        {
            let mut fields = header.split_ascii_whitespace();
            let [
                Some(stamp),
                Some(host),
                Some(format),
                Some(compressor),
                None,
            ] = std::array::from_fn(|_| fields.next())
            else {
                bail!("invalid RPM build header: {header}");
            };
            assert_eq!(format, "cpio", "{artifact}: payload format");
            let stamp = stamp.parse()?;
            if let Some(epoch) = buildtime {
                assert_eq!(stamp, epoch, "{artifact}: build time");
                assert_eq!(host, "ubs.invalid", "{artifact}: build host");
                compressors[index] = compressor;
            } else {
                assert_native_build_date(artifact, stamp, started, finished)?;
            }
        }
        // rpm still owns the selected compressor and individual payload mtimes.
        if buildtime.is_some() {
            if let Some(previous) = &previous_payload_headers {
                assert_eq!(*previous, compressors);
            } else {
                previous_payload_headers = Some(compressors.map(str::to_owned));
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires rootless Podman, a capped root filesystem, and the pinned Leap patch fixture"]
fn rpm_service_entry_matches_local() -> Result<()> {
    let LeapPatchSetup {
        mounts,
        budget,
        profile,
        staging,
        mut harness,
    } = leap_patch_setup()?;
    let mut fixture = Fixture::prepare_with_extra_rpms(false, FILECAPS_RPMS)?;
    let comparison = compare_native(
        &mut harness,
        staging.path(),
        &mounts,
        (
            profile,
            TrustedProfile {
                id: PROFILE.into(),
                bootstrap_id: BOOTSTRAP.into(),
                bootstrap_sha256: Sha256::digest(LOCK).into(),
                architecture: ARCH.into(),
                isolation: IsolationClass::Container,
            },
        ),
        budget,
        inputs(&mut fixture, FILECAPS_BUILD_PROBE)?,
    )?;
    for log in &comparison.logs {
        for marker in [
            "recipe_checks=enabled format=rpm action=tool-decides",
            "# TOTAL: 45",
            "# FAIL:  0",
        ] {
            assert_check_marker(log, marker, true)?;
        }
    }
    assert_artifacts(&comparison.local, &[&fixture.binary, &fixture.source_rpm])?;
    for output in [comparison.local.path(), comparison.service.path()] {
        for entry in fs::read_dir(output)? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            ensure!(
                !name.starts_with("patch-debuginfo-") && !name.starts_with("patch-debugsource-"),
                "unexpected debug RPM {name} in {}",
                output.display()
            );
        }
    }

    let inspect = |root: &OciRoot, outputs: &Path| {
        inspect_offline(
            IMAGE,
            &[
                (root.0.path(), "/fixture"),
                (&outputs.join(&fixture.binary), "/result.rpm"),
                (&outputs.join(&fixture.source_rpm), "/result.src.rpm"),
            ],
            r#"
            for alias in bin sbin lib; do
                target=$(readlink "/fixture/$alias")
                case "$target" in "usr/$alias"|"/usr/$alias") ;; *) exit 1;; esac
                printf '%s\n' "$target"
            done
            test "$(rpm -qp --qf '%{NAME}:%{SOURCEPACKAGE}' /result.src.rpm)" = 'patch:1'
            rpm -qp --qf '%{NAME} %{EPOCH} %{VERSION} %{RELEASE} %{ARCH}\n' /result.rpm
            rpm -qp --qf '%{NAME} %{EPOCH} %{VERSION} %{RELEASE}\n' /result.src.rpm
            rpm --noplugins --root /fixture -q filesystem gcc rpm-build >&2
            installed=$(rpm --noplugins --root /fixture -qa --qf '%{NAME} %{EPOCH} %{VERSION} %{RELEASE} %{ARCH}\n')
            printf '%s\n' "$installed" | sort
            if rpm -q patch >&2; then exit 1; fi
            rpm -i /result.rpm >&2
            rpm -V patch >&2
            test "$(stat -c '%a:%U:%G' /usr/bin/patch)" = '755:root:root'
            printf 'old\n' >/tmp/value
            printf '%s\n' '--- /tmp/value' '+++ /tmp/value' '@@ -1 +1 @@' '-old' '+new' |
                /usr/bin/patch /tmp/value >&2
            grep -Fxq new /tmp/value
            "#,
        )
    };
    // Compare installed NEVRA inventory and native output metadata, not the
    // build timestamps or the byte streams of independently produced RPMs.
    assert_eq!(
        String::from_utf8(inspect(&comparison.local_root, comparison.local.path())?)?,
        String::from_utf8(inspect(
            &comparison.service_root,
            comparison.service.path()
        )?)?
    );
    Ok(())
}

#[test]
fn rejects_nonempty_install_target_without_modifying_it() -> Result<()> {
    let staging = tempdir()?;
    let root = tempdir()?;
    let existing = root.path().join("existing");
    fs::write(&existing, b"preserve this")?;
    let recipe = b"Name: patch\n";
    let mut file = tempfile::tempfile()?;
    file.write_all(recipe)?;
    let run = LocalRun::new(
        PublicInputs {
            local_id: LOCAL_ID.into(),
            project: PROJECT.into(),
            repository: "standard".into(),
            package: "patch".into(),
            flavor: None,
            architecture: ARCH.into(),
            recipe: "patch.spec".into(),
            config: None,
            sources: vec![Source {
                name: "patch.spec".into(),
                object: InputObject {
                    file,
                    size_bytes: u64::try_from(recipe.len())?,
                    sha256: Sha256::digest(recipe).into(),
                },
                md5: None,
            }],
            dependencies: Vec::new(),
            runscripts: None,
        },
        container_profile(ID_MAP.as_bytes()),
        budget(false),
    )?;
    let mut podman = Podman {
        runner: env!("CARGO_BIN_EXE_ubs-builder-runner").into(),
        image: IMAGE.into(),
    };
    let error = run
        .install(
            FreshRoot::directory(root.path()),
            Session {
                backend: Backend::Container(&mut podman),
                cancellation: &LocalCancellation::default(),
                events: &mut |_| {},
                staging: staging.path(),
            },
        )
        .expect_err("install must reject a caller's nonempty directory before launching Podman");
    ensure!(
        format!("{error:#}").contains("not empty"),
        "wrong install failure: {error:#}"
    );
    assert_eq!(
        fs::read(existing)?,
        b"preserve this",
        "rejected install touched existing data"
    );
    assert!(
        fs::read_dir(staging.path())?.next().is_none(),
        "rejected install leaked staged inputs"
    );
    Ok(())
}
