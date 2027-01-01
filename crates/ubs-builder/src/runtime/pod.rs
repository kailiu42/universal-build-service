// SPDX-License-Identifier: Apache-2.0

use std::{
    env,
    fs::{self, File},
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, symlink},
    path::{Component, Path, PathBuf},
    process::Command,
    str::FromStr,
};

use anyhow::{Context, Result, bail, ensure};
use capctl::{Cap, CapSet, CapState, caps::ambient};
use rustix::{
    fs::{Mode, OFlags, major, minor, open},
    mount::{MountFlags, UnmountFlags, mount, mount_bind, unmount},
    process::geteuid,
};
use ubs_proto::builder::{PROTOCOL_MINOR, v1::IsolationClass};

use super::{BUILD_UID, Outputs, StartContext, guest, isolation, run_session};
use crate::{
    core::{Budget, TrustedProfile},
    driver::read_frame,
};

const WORK: &str = "/work";
const INPUT: &str = "/input";
const OUTPUT: &str = "/output";
const ROOT: &str = "/work/.mount";
const PROC: &str = "/work/.mount/proc";
const PROC_STATUS: &str = "/work/.mount/proc/self/status";
const STATUS_TOOL: &str = "/usr/bin/cat";
const PRIVATE_FS: MountFlags = MountFlags::NOSUID
    .union(MountFlags::NODEV)
    .union(MountFlags::NOEXEC);

/// Exit status reserved for the trusted runner's Pod isolation refusal.
pub const POD_ISOLATION_EXIT_CODE: i32 = 79;

/// The native Pod runner could not establish its required isolation.
#[derive(Debug, thiserror::Error)]
#[error("Pod isolation setup refused: {0:#}")]
pub struct PodIsolationError(#[source] anyhow::Error);

/// Platform runtime pinned by the trusted Pod launcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PodRuntime {
    /// A Pod in its own user namespace.
    Userns,
    /// A Kata Pod with a VM boundary.
    Kata,
}

impl PodRuntime {
    /// Return the framed runtime's expected execution profile class.
    #[must_use]
    pub const fn isolation(self) -> IsolationClass {
        match self {
            Self::Userns => IsolationClass::Container,
            Self::Kata => IsolationClass::Kata,
        }
    }
}

impl FromStr for PodRuntime {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "userns" => Ok(Self::Userns),
            "kata" => Ok(Self::Kata),
            _ => bail!("expected Pod runtime userns or kata"),
        }
    }
}

/// Run the native Pod builder as PID 1 with framed input and output on private pipes.
///
/// The launcher must create fresh mount, PID and network namespaces, preserve
/// `/work` as cwd, and supply the trusted execution profile.
///
/// # Errors
/// Returns [`PodIsolationError`] if the configured isolation cannot be established.
pub fn run_pod(runtime: PodRuntime, profile: &TrustedProfile) -> Result<()> {
    let cgroup = prepare(runtime, profile).map_err(PodIsolationError)?;
    let objects = File::from(open(
        "/input/objects",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = objects.metadata()?;
    ensure!(meta.is_file(), "invalid object table file");
    let mut input = io::stdin();
    let frame = read_frame(&mut input)?;
    ensure!(
        frame.seq == 1 && frame.minor == PROTOCOL_MINOR,
        "unexpected Start frame"
    );
    run_session(
        input,
        frame,
        Outputs {
            control: &mut io::stdout().lock(),
            data: None,
            control_seq: 0,
        },
        StartContext {
            objects: &objects,
            object_bytes: meta.len(),
            root: Path::new(ROOT),
            disk: super::disk::DiskSource::SharedFilesystem,
            profile,
            cgroup: cgroup.as_deref(),
            procfs: PROC,
            local: None,
            preflight: |budget: Budget, arch_install, _: &mut dyn FnMut() -> Result<()>| {
                if let Some(cgroup) = cgroup.as_deref() {
                    check_cgroup(cgroup, budget)?;
                }
                drop_setup_capabilities(arch_install)?;
                Ok(guest::ToolLauncher::Direct)
            },
        },
    )
}

fn prepare(runtime: PodRuntime, profile: &TrustedProfile) -> Result<Option<String>> {
    ensure!(
        runtime.isolation() == profile.isolation,
        "mismatched Pod runner execution profile"
    );
    ensure!(
        std::process::id() == 1 && geteuid().is_root() && env::current_dir()? == Path::new(WORK),
        "Pod builder requires namespaced PID 1, root setup and /work as cwd"
    );
    for kind in ["mnt", "net"] {
        ensure!(
            fs::read_link(format!("/proc/self/ns/{kind}"))?
                != fs::read_link(format!("/proc/1/ns/{kind}"))?,
            "Pod builder has no private {kind} namespace"
        );
    }
    check_descriptors()?;
    let network = fs::read_to_string("/proc/self/net/dev")?;
    let mut interfaces = network.lines().skip(2);
    ensure!(
        interfaces
            .next()
            .and_then(|line| line.split_once(':'))
            .is_some_and(|(name, _)| name.trim() == "lo")
            && interfaces.next().is_none()
            && fs::read_to_string("/proc/self/net/route")?.lines().count() <= 1,
        "Pod builder network is not loopback-only"
    );
    check_profile(runtime)?;
    for path in [
        "/ticket",
        "/job",
        "/var/run/secrets/kubernetes.io/serviceaccount",
    ] {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => bail!("unexpected credential or controller volume at {path}"),
            Err(error) => return Err(error).with_context(|| format!("check {path}")),
        }
    }
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    check_workspace_mounts(runtime, &mounts)?;
    for path in [WORK, INPUT, OUTPUT] {
        owned_dir(path)?;
    }
    let cgroup = unified_cgroup(&mounts)?;
    ensure!(
        cgroup.is_some() || runtime == PodRuntime::Kata,
        "missing task cgroup v2"
    );
    // Keep driver-owned staging outside the runner's view. The detached mount
    // stays available to the driver in the parent mount namespace.
    unmount(OUTPUT, UnmountFlags::empty()).context("hide verified output staging from runner")?;

    fs::create_dir(ROOT).context("create fresh Pod build root")?;
    let root = owned_dir(ROOT)?;
    ensure!(
        root.dev() == owned_dir(WORK)?.dev(),
        "build root is not on the checked work filesystem"
    );
    mount_root()?;
    guest::restrict_vsock()?;
    // Keep SETFCAP only until Start determines whether Arch needs it.
    drop_setup_capabilities(true)?;
    Ok(cgroup)
}

fn check_descriptors() -> Result<()> {
    // Keep the paths, not DirEntry handles, so the enumeration FD closes.
    let paths = fs::read_dir("/proc/self/fd")?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    for path in paths {
        let fd: u32 = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid procfs descriptor name")?
            .parse()?;
        ensure!(
            fd <= 2 || fs::read_link(path).is_err_and(|err| err.kind() == io::ErrorKind::NotFound),
            "unexpected inherited Pod descriptor {fd}"
        );
    }
    for fd in 0..=2 {
        ensure!(
            fs::metadata(format!("/proc/self/fd/{fd}"))?
                .file_type()
                .is_fifo(),
            "Pod builder stdio must use private pipes"
        );
    }
    Ok(())
}

fn status_value<'a>(status: &'a str, name: &str) -> Result<&'a str> {
    status
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| (key == name).then(|| value.trim()))
        .with_context(|| format!("missing process status {name}"))
}

fn status_caps(status: &str, name: &str) -> Result<u64> {
    Ok(u64::from_str_radix(status_value(status, name)?, 16)?)
}

// Only capabilities already admitted for the legacy Pod launcher, and no
// inheritable/ambient capabilities. SETPCAP is deliberately not required.
const POD_CAPS: u64 = 0x8024_10fb;
const TOOL_CAPS: u64 = 0x0004_00eb;

fn check_profile(runtime: PodRuntime) -> Result<()> {
    let status = fs::read_to_string("/proc/self/status")?;
    ensure!(
        status_value(&status, "NoNewPrivs")? == "1" && status_value(&status, "Seccomp")? == "2",
        "Pod builder requires no-new-privileges and enforced seccomp"
    );
    for name in ["CapPrm", "CapEff", "CapBnd"] {
        ensure!(
            status_caps(&status, name)? & !POD_CAPS == 0,
            "unexpected Pod {name}"
        );
    }
    for name in ["CapInh", "CapAmb"] {
        ensure!(status_caps(&status, name)? == 0, "unexpected Pod {name}");
    }
    if runtime == PodRuntime::Userns {
        for name in ["uid_map", "gid_map"] {
            let map = fs::read_to_string(format!("/proc/self/{name}"))?;
            ensure!(mapped_build_ids(&map), "missing non-host Pod {name}");
        }
        ensure!(
            fs::read_to_string("/proc/self/attr/current")?.trim() == "ubs-pod-build (enforce)",
            "the approved AppArmor profile is not enforcing"
        );
    }
    Ok(())
}

fn mapped_build_ids(map: &str) -> bool {
    let mut fields = map.split_ascii_whitespace();
    fields.next() == Some("0")
        && fields
            .next()
            .and_then(|id| id.parse::<u32>().ok())
            .is_some_and(|id| id > 0)
        && fields
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n > BUILD_UID)
        && fields.next().is_none()
}

fn owned_dir(path: &str) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
        "untrusted directory {path}"
    );
    Ok(meta)
}

fn check_workspace_mounts(runtime: PodRuntime, mounts: &str) -> Result<()> {
    let mut outer = false;
    let roles = [(WORK, false), (INPUT, true), (OUTPUT, false)];
    let mut sources = [None; 3];
    for row in mounts.lines() {
        let (mount, filesystem) = row.split_once(" - ").context("invalid mountinfo")?;
        let mut fields = mount.split_ascii_whitespace().skip(2);
        let device = fields.next().context("missing mount device")?;
        let root = fields.next().context("missing mount root")?;
        let path = fields.next().context("missing mount target")?;
        let options = fields.next().context("missing mount options")?;
        let has = |option| options.split(',').any(|v| v == option);
        if path == "/" {
            ensure!(!outer && has("ro"), "Pod tooling image must be read-only");
            outer = true;
        } else if let Some(i) = roles.iter().position(|&(target, _)| path == target) {
            let (name, ro) = roles[i];
            ensure!(
                sources[i].is_none()
                    && !filesystem.starts_with("tmpfs ")
                    && !filesystem.starts_with("ramfs ")
                    && has("ro") == ro
                    && has("rw") != ro
                    && (path != WORK || !has("noexec"))
                    && !fields
                        .any(|flag| flag.starts_with("shared:") || flag.starts_with("master:")),
                "wrong filesystem, permissions or propagation at {name}"
            );
            if path == WORK && runtime == PodRuntime::Kata {
                // Kata bind-mounts the disk workspace from its guest filesystem
                // share. A generic VM flag would also match a virtualized node.
                let mut filesystem = filesystem.split_ascii_whitespace();
                ensure!(
                    matches!(filesystem.next(), Some("virtiofs" | "9p"))
                        && filesystem.next() == Some("kataShared")
                        && filesystem.next().is_some()
                        && filesystem.next().is_none(),
                    "Kata guest workspace at {WORK} must be mounted from virtiofs or 9p kataShared"
                );
            }
            sources[i] = Some((device, root));
        } else {
            ensure!(
                !roles
                    .iter()
                    .any(|&(target, _)| Path::new(path).starts_with(target)),
                "unexpected child mount at {path}"
            );
        }
    }
    ensure!(
        outer && sources.iter().all(Option::is_some),
        "missing approved Pod mounts"
    );
    let [work, input, output] = sources;
    ensure!(
        work != input && work != output && input != output,
        "Pod workspace mounts are not distinct"
    );
    Ok(())
}

fn mount_root() -> Result<()> {
    let root = Path::new(ROOT);
    for dir in ["proc", "dev", "dev/pts", "dev/shm", "run"] {
        fs::create_dir(root.join(dir))?;
    }
    mount("proc", PROC, "proc", PRIVATE_FS | MountFlags::RDONLY, None)?;
    ensure!(
        status_value(&fs::read_to_string(PROC_STATUS)?, "Pid")? == "1",
        "buildroot proc does not expose the private PID namespace"
    );
    let dev = root.join("dev");
    for (name, expected_major, expected_minor) in
        isolation::DEVICES.into_iter().chain([("full", 1, 7)])
    {
        let source = Path::new("/dev").join(name);
        let dest = dev.join(name);
        File::create_new(&dest)?;
        mount_bind(&source, &dest)?;
        let node = fs::symlink_metadata(&dest)?;
        ensure!(
            node.file_type().is_char_device()
                && major(node.rdev()) == expected_major
                && minor(node.rdev()) == expected_minor,
            "unexpected device at {name}"
        );
    }
    mount(
        "devpts",
        dev.join("pts"),
        "devpts",
        MountFlags::NOSUID | MountFlags::NOEXEC,
        Some(c"newinstance,ptmxmode=0666,mode=0620"),
    )?;
    ensure!(
        fs::metadata(dev.join("pts"))?.dev() != fs::metadata("/dev/pts")?.dev(),
        "buildroot devpts is not private"
    );
    mount(
        "tmpfs",
        dev.join("shm"),
        "tmpfs",
        PRIVATE_FS,
        Some(c"size=16M,mode=1777"),
    )?;
    symlink("pts/ptmx", dev.join("ptmx"))?;
    symlink("/proc/self/fd", dev.join("fd"))?;
    for (name, target) in [("stdin", "fd/0"), ("stdout", "fd/1"), ("stderr", "fd/2")] {
        symlink(target, dev.join(name))?;
    }
    isolation::require_fresh_root(root)
}

fn child_status(command: &mut Command) -> Result<String> {
    let output = command.env_clear().arg(PROC_STATUS).output()?;
    ensure!(
        output.status.success(),
        "Pod status probe exited with {}",
        output.status
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn drop_setup_capabilities(arch_install: bool) -> Result<()> {
    let mut tools: CapSet = [
        Cap::CHOWN,
        Cap::DAC_OVERRIDE,
        Cap::FOWNER,
        Cap::KILL,
        Cap::SETGID,
        Cap::SETUID,
        Cap::SYS_CHROOT,
    ]
    .into_iter()
    .collect();
    if arch_install {
        tools.add(Cap::SETFCAP);
    }
    let initial = CapState::get_current()?;
    ensure!(
        initial.effective & tools == tools,
        "required build tool capabilities are missing"
    );
    ambient::clear()?;
    CapState {
        effective: tools,
        permitted: tools,
        inheritable: CapSet::empty(),
    }
    .set_current()?;
    // OCI does not grant SETPCAP; do not attempt to change the bounding set.
    // With inherited NNP, exec cannot restore capabilities removed above.
    let status = child_status(&mut Command::new(STATUS_TOOL))?;
    for name in ["CapPrm", "CapEff"] {
        ensure!(
            status_caps(&status, name)? == TOOL_CAPS | if arch_install { 1 << 31 } else { 0 },
            "build tool exec has wrong {name}"
        );
    }
    Ok(())
}

fn unified_cgroup(mounts: &str) -> Result<Option<String>> {
    let memberships = fs::read_to_string("/proc/self/cgroup")?;
    let Some(group) = memberships
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
    else {
        // Dedicated Kata can use cgroup v1 (in particular its devices controller).
        return Ok(None);
    };
    for row in mounts.lines() {
        let Some((mount, fs)) = row.split_once(" - ") else {
            continue;
        };
        if !fs.starts_with("cgroup2 ") {
            continue;
        }
        let mut fields = mount.split_ascii_whitespace().skip(3);
        let root = fields.next().context("missing cgroup mount root")?;
        let target = fields.next().context("missing cgroup target")?;
        let options = fields.next().context("missing cgroup options")?;
        if target != isolation::CGROUP {
            continue;
        }
        ensure!(
            options.split(',').any(|flag| flag == "ro"),
            "writable Pod cgroup mount"
        );
        let suffix = Path::new(group).strip_prefix(root)?;
        ensure!(
            suffix
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
            "non-canonical Pod cgroup membership"
        );
        let mut path = PathBuf::from(target);
        path.push(suffix);
        ensure!(
            path.join("cgroup.procs").is_file(),
            "Pod cgroup is not visible"
        );
        return Ok(Some(
            path.to_str().context("invalid Pod cgroup path")?.to_owned(),
        ));
    }
    Ok(None)
}

fn check_cgroup(cgroup: &str, budget: Budget) -> Result<()> {
    let cgroup = Path::new(cgroup);
    let cpu = fs::read_to_string(cgroup.join("cpu.max"))?;
    let mut parts = cpu.split_whitespace();
    let quota: u64 = parts.next().context("missing Pod CPU quota")?.parse()?;
    let period: u64 = parts.next().context("missing Pod CPU period")?.parse()?;
    let memory: u64 = fs::read_to_string(cgroup.join("memory.max"))?
        .trim()
        .parse()?;
    ensure!(
        period > 0
            && u128::from(quota) * 1000 == u128::from(period) * u128::from(budget.cpu_limit_millis)
            && memory == budget.memory_bytes,
        "Pod cgroup ceilings do not match Start"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISK_MOUNTS: &str = concat!(
        "1 0 0:1 / / ro - overlay overlay rw\n",
        "2 1 8:1 /volumes/work /work rw - xfs /dev/sda rw\n",
        "3 1 8:1 /volumes/input /input ro - xfs /dev/sda rw\n",
        "4 1 8:1 /volumes/output /output rw - xfs /dev/sda rw\n",
    );
    const DISK_WORK: &str = "2 1 8:1 /volumes/work /work rw - xfs /dev/sda rw\n";

    #[test]
    fn mismatched_pod_profile_is_rejected_before_build_setup() {
        let profile = TrustedProfile {
            id: "native-pod".into(),
            bootstrap_id: "pod-bootstrap".into(),
            bootstrap_sha256: [1; 32],
            isolation: IsolationClass::Container,
            architecture: "x86_64".into(),
        };
        let error = run_pod(PodRuntime::Kata, &profile).unwrap_err();
        assert!(error.is::<PodIsolationError>(), "{error:#}");
    }

    #[test]
    fn disk_emptydirs_can_share_a_device_but_not_a_directory() {
        assert!(check_workspace_mounts(PodRuntime::Userns, DISK_MOUNTS).is_ok());
        for wrong in [
            DISK_MOUNTS.replace("/volumes/output", "/volumes/work"),
            DISK_MOUNTS.replace("/input ro", "/input rw"),
            DISK_MOUNTS.replace("/output rw", "/output rw shared:17"),
            DISK_MOUNTS.replace("xfs /dev/sda", "tmpfs tmpfs"),
        ] {
            assert!(
                check_workspace_mounts(PodRuntime::Userns, &wrong).is_err(),
                "{wrong}"
            );
        }
    }

    #[test]
    fn kata_requires_guest_shared_filesystem_at_work() -> Result<()> {
        for fs in ["virtiofs", "9p"] {
            let mounts = DISK_MOUNTS.replace("xfs /dev/sda", &format!("{fs} kataShared"));
            check_workspace_mounts(PodRuntime::Kata, &mounts)?;
        }

        let virtual_node = DISK_MOUNTS.replace("xfs /dev/sda", "ext4 /dev/vda");
        for mounts in [DISK_MOUNTS, &virtual_node] {
            check_workspace_mounts(PodRuntime::Userns, mounts)?;
            let error = check_workspace_mounts(PodRuntime::Kata, mounts).unwrap_err();
            assert!(error.to_string().contains("Kata guest workspace at /work"));
        }

        for row in [
            "2 1 8:1 /volumes/work /work rw - ext4 kataShared rw\n",
            "2 1 8:1 /volumes/work /work rw - virtiofs kataSharedExtra rw\n",
            "2 1 8:1 /volumes/work /work rw - virtiofs other rw,kataShared\n",
            "2 1 8:1 /volumes/work /work rw virtiofs kataShared rw\n",
            "2 1 8:1 /volumes/work /work rw - virtiofs kataShared\n",
            "",
        ] {
            let wrong = DISK_MOUNTS.replace(DISK_WORK, row);
            assert!(
                check_workspace_mounts(PodRuntime::Kata, &wrong).is_err(),
                "{wrong}"
            );
        }
        let wrong = format!("{DISK_MOUNTS}5 1 0:9 / /unrelated rw - virtiofs kataShared rw\n");
        assert!(check_workspace_mounts(PodRuntime::Kata, &wrong).is_err());
        Ok(())
    }
}
