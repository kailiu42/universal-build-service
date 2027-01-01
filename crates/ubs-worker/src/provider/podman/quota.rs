//! Read-only proof of a preprovisioned XFS project-quota layout.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Read,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::fs::{self as rfs, FlockOperation, Mode, OFlags};
use serde::Deserialize;

use crate::config::PodmanSettings;

use super::probe;

pub(super) const ROLES: [&str; 4] = ["root", "input", "output", "tmp"];

pub(super) struct Layout {
    root: PathBuf,
    // Lock the directory inode itself, not a replaceable sentinel file.
    lock: File,
    inode: (u64, u64),
    mount: Mount,
    slots: Vec<Slot>,
}

pub(super) struct Slot {
    dir: PathBuf,
    inode: (u64, u64),
    leaves: [Leaf; 4],
}

struct Leaf {
    inode: (u64, u64),
    project: u32,
    bytes: u64,
    inodes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    invocation_id: String,
    device: String,
    projects: Vec<Project>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    id: u32,
    hard_bytes: u64,
    hard_inodes: u64,
    soft_bytes: u64,
    soft_inodes: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct Mount {
    id: u64,
    device: String,
}

impl Layout {
    pub(super) fn open(settings: &PodmanSettings, slots: u32) -> Result<Self> {
        let root = &settings.quota_root;
        super::bind_path(root)?;
        trusted_path(root, true)?;
        let lock = directory(root)?;
        rfs::flock(&lock, FlockOperation::NonBlockingLockExclusive)
            .context("acquire exclusive Podman quota directory lock")?;
        let inode = identity(&lock)?;
        let mount = mount(&lock, root)?;
        verify_no_realtime(&lock)?;
        let snapshot = snapshot(slots)?;
        ensure!(
            snapshot.device == mount.device,
            "quota snapshot device mismatch"
        );
        let mut projects = HashMap::new();
        for project in snapshot.projects {
            ensure!(
                project.id != 0 && projects.insert(project.id, project).is_none(),
                "invalid or duplicate project in quota snapshot"
            );
        }
        let mut ids = HashSet::from([inode]);
        let mut layout = Vec::new();
        for index in 0..slots {
            let dir = root.join(index.to_string());
            let slot = directory(&dir)?;
            let inode = identity(&slot)?;
            ensure!(ids.insert(inode), "aliased Podman slot directory");
            verify_dir(&slot, &dir, 0o700, mount.id)?;
            let mut leaves = Vec::with_capacity(ROLES.len());
            for (role, limit) in settings.volumes() {
                let path = dir.join(role);
                let fd = directory(&path)?;
                verify_dir(&fd, &path, role_mode(role), mount.id)?;
                let inode = identity(&fd)?;
                ensure!(ids.insert(inode), "aliased Podman project directory");
                let project = project_id(&fd, &path)?;
                let record = projects.remove(&project).with_context(|| {
                    format!(
                        "missing or reused XFS project {project} for {}",
                        path.display()
                    )
                })?;
                verify_record(&record, limit.bytes, limit.inodes)?;
                let leaf = Leaf {
                    inode,
                    project,
                    bytes: limit.bytes,
                    inodes: limit.inodes,
                };
                leaf.check(&fd, &path, false)?;
                leaves.push(leaf);
            }
            layout.push(Slot {
                dir,
                inode,
                leaves: leaves
                    .try_into()
                    .ok()
                    .context("incomplete Podman project layout")?,
            });
        }
        ensure!(
            projects.is_empty(),
            "unexpected projects in Podman quota snapshot"
        );
        Ok(Self {
            root: root.clone(),
            lock,
            inode,
            mount,
            slots: layout,
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        self.check_root()?;
        for slot in &self.slots {
            slot.check(self.mount.id, false)?;
        }
        Ok(())
    }

    pub(super) fn slot(&self, index: u32) -> Result<&Slot> {
        self.check_root()?;
        let slot = self
            .slots
            .get(index as usize)
            .context("unknown Podman slot")?;
        slot.check(self.mount.id, true)?;
        Ok(slot)
    }

    fn check_root(&self) -> Result<()> {
        trusted_path(&self.root, true)?;
        let current = directory(&self.root)?;
        ensure!(
            identity(&current)? == self.inode
                && identity(&self.lock)? == self.inode
                && mount(&current, &self.root)? == self.mount,
            "Podman quota mount or locked directory changed"
        );
        Ok(())
    }
}

impl Slot {
    pub(super) fn path(&self, role: &str) -> PathBuf {
        self.dir.join(role)
    }

    pub(super) fn root_bytes(&self) -> u64 {
        self.leaves[0].bytes
    }

    fn check(&self, mount: u64, project: bool) -> Result<()> {
        let dir = directory(&self.dir)?;
        ensure!(
            identity(&dir)? == self.inode,
            "Podman slot directory changed"
        );
        verify_dir(&dir, &self.dir, 0o700, mount)?;
        for (role, leaf) in ROLES.into_iter().zip(&self.leaves) {
            let path = self.path(role);
            let fd = directory(&path)?;
            verify_dir(&fd, &path, role_mode(role), mount)?;
            leaf.check(&fd, &path, project)?;
        }
        Ok(())
    }
}

impl Leaf {
    fn check(&self, fd: &File, path: &Path, project: bool) -> Result<()> {
        // XFS statvfs prefers soft limits. Exact hard limits and zero soft
        // limits come from the privileged invocation snapshot, not statvfs.
        let stat = rfs::fstatvfs(fd)?;
        ensure!(
            identity(fd)? == self.inode
                && stat.f_blocks.checked_mul(stat.f_frsize) == Some(self.bytes)
                && stat.f_files == self.inodes
                && (!project || project_id(fd, path)? == self.project),
            "Podman quota identity or geometry changed at {}",
            path.display(),
        );
        Ok(())
    }
}

fn role_mode(role: &str) -> u32 {
    if role == "root" { 0o777 } else { 0o700 }
}

fn directory(path: &Path) -> Result<File> {
    Ok(rfs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .with_context(|| format!("open Podman directory {}", path.display()))?
    .into())
}

fn verify_dir(fd: &File, path: &Path, mode: u32, mount: u64) -> Result<()> {
    let meta = fd.metadata()?;
    ensure!(
        meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o7777 == mode
            && mount_id(fd)? == mount,
        "unexpected ownership, permissions or mount at {}",
        path.display(),
    );
    Ok(())
}

fn identity(fd: &File) -> Result<(u64, u64)> {
    let meta = fd.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

fn trusted_path(path: &Path, worker_root: bool) -> Result<()> {
    ensure!(
        path.is_absolute() && path.canonicalize()?.as_os_str() == path.as_os_str(),
        "noncanonical path {}",
        path.display()
    );
    let uid = rustix::process::geteuid().as_raw();
    for dir in path.ancestors() {
        let meta = fs::symlink_metadata(dir)?;
        let valid = if worker_root && dir == path {
            meta.uid() == uid && meta.mode() & 0o7777 == 0o700
        } else {
            (meta.uid() == 0 || worker_root && meta.uid() == uid) && meta.mode() & 0o022 == 0
        };
        ensure!(
            meta.is_dir() && valid,
            "untrusted path component {}",
            dir.display()
        );
    }
    Ok(())
}

pub(super) fn mount_id(fd: &File) -> Result<u64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))?;
    Ok(info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .context("missing kernel mount ID")?
        .trim()
        .parse()?)
}

fn mount(fd: &File, root: &Path) -> Result<Mount> {
    let id = mount_id(fd)?;
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    let device = enforcing_device(&mounts, id, root)?;
    Ok(Mount { id, device })
}

fn enforcing_device(mounts: &str, id: u64, root: &Path) -> Result<String> {
    let mut device = None;
    for line in mounts.lines() {
        let (left, right) = line.split_once(" - ").context("malformed mountinfo")?;
        let mut fields = left.split_ascii_whitespace();
        let current: u64 = fields.next().context("missing mount ID")?.parse()?;
        let dev = fields.nth(1).context("missing mount device")?;
        let fs_root = fields.next().context("missing mount root")?;
        let target = Path::new(fields.next().context("missing mount target")?);
        let options = fields.next().context("missing mount options")?;
        ensure!(
            !target.starts_with(root) || (target == root && current == id),
            "stacked or nested mount in Podman quota layout"
        );
        if current == id {
            let mut right = right.split_ascii_whitespace();
            ensure!(
                fs_root == "/"
                    && options.split(',').any(|option| option == "rw")
                    && right.next() == Some("xfs")
                    && right.nth(1).is_some_and(|options| {
                        options
                            .split(',')
                            .any(|option| matches!(option, "prjquota" | "pquota"))
                            && options.split(',').any(|option| option == "rw")
                    }),
                "Podman requires an XFS mount with enforced project quotas",
            );
            ensure!(device.replace(dev).is_none(), "duplicate quota mount ID");
        }
    }
    let dev = device.context("missing XFS quota mount")?;
    ensure!(
        mounts
            .lines()
            .filter(|line| line.split_ascii_whitespace().nth(2) == Some(dev))
            .count()
            == 1,
        "XFS quota mount has host mount aliases",
    );
    Ok(dev.to_owned())
}

fn snapshot(slots: u32) -> Result<Snapshot> {
    let invocation = std::env::var("INVOCATION_ID").context("missing systemd invocation ID")?;
    ensure!(
        invocation.len() == 32
            && invocation
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "invalid systemd invocation ID"
    );
    let path = PathBuf::from(format!("/run/ubs-podman/{invocation}.json"));
    trusted_path(Path::new("/run/ubs-podman"), false)?;
    let fd = File::from(
        rfs::open(
            &path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| format!("open root-owned project quota snapshot {}", path.display()))?,
    );
    let meta = fd.metadata()?;
    let max = 4096 + u64::from(slots) * 1024;
    ensure!(
        meta.is_file()
            && meta.uid() == 0
            && meta.mode() & 0o022 == 0
            && meta.nlink() == 1
            && meta.len() <= max,
        "untrusted or oversized project quota snapshot"
    );
    let value: Snapshot = serde_json::from_reader(fd.take(max + 1))?;
    ensure!(
        value.invocation_id == invocation,
        "stale project quota snapshot"
    );
    Ok(value)
}

fn verify_record(record: &Project, bytes: u64, inodes: u64) -> Result<()> {
    ensure!(
        bytes > 0
            && inodes > 1
            && record.hard_bytes == bytes
            && record.hard_inodes == inodes
            && record.soft_bytes == 0
            && record.soft_inodes == 0,
        "project {} has incompatible XFS hard or soft limits",
        record.id
    );
    Ok(())
}

fn project_id(fd: &File, path: &Path) -> Result<u32> {
    let stat = xfs_stat(fd, "stat -v")?;
    parse_project(&stat).with_context(|| format!("verify XFS project flags at {}", path.display()))
}

fn verify_no_realtime(fd: &File) -> Result<()> {
    let stat = xfs_stat(fd, "statfs")?;
    let mut realtime = stat
        .lines()
        .filter_map(|line| line.strip_prefix("geom.rtblocks = "));
    ensure!(
        realtime.next() == Some("0") && realtime.next().is_none(),
        "Podman quota filesystem has unknown or nonzero realtime geometry"
    );
    Ok(())
}

fn xfs_stat(fd: &File, command: &str) -> Result<String> {
    let output = probe::capture(
        probe::timed("/sbin/xfs_io")
            .args(["-r", "-c", command])
            .arg(format!(
                "/proc/{}/fd/{}",
                std::process::id(),
                fd.as_raw_fd()
            )),
        "read kernel XFS attributes",
    )?;
    Ok(String::from_utf8(output.stdout)?)
}

fn parse_project(stat: &str) -> Result<u32> {
    let mut flags = None;
    let mut project = None;
    for line in stat.lines() {
        if let Some(value) = line.strip_prefix("fsxattr.xflags = 0x") {
            let flag = value
                .split_ascii_whitespace()
                .next()
                .context("missing XFS flags")?;
            ensure!(
                flags.replace(u32::from_str_radix(flag, 16)?).is_none(),
                "duplicate XFS flags"
            );
        } else if let Some(value) = line.strip_prefix("fsxattr.projid = ") {
            ensure!(
                project.replace(value.parse::<u32>()?).is_none(),
                "duplicate XFS project ID"
            );
        }
    }
    let flags = flags.context("missing XFS flags")?;
    // PROJINHERIT is mandatory. Reject realtime allocation/inheritance: its
    // blocks have a different quota counter than the hard data-block limit.
    ensure!(
        flags & 0x200 != 0 && flags & 0x101 == 0,
        "unsafe XFS project flags"
    );
    project
        .filter(|id| *id != 0)
        .context("invalid XFS project ID")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_quota_accounting_without_enforcement_and_nested_mounts() -> Result<()> {
        let root = Path::new("/work/ubs");
        let valid = "30 1 8:1 / /work rw - xfs /dev/example rw,prjquota";
        assert_eq!(enforcing_device(valid, 30, root)?, "8:1");
        assert!(enforcing_device(&valid.replace("prjquota", "pqnoenforce"), 30, root).is_err());
        let alias =
            format!("{valid}\n31 30 8:1 /ubs/0/root /alias rw - xfs /dev/example rw,prjquota");
        assert!(enforcing_device(&alias, 30, root).is_err());
        let nested = format!("{valid}\n31 30 0:1 / /work/ubs/0/root rw - tmpfs tmpfs rw");
        assert!(enforcing_device(&nested, 30, root).is_err());
        Ok(())
    }

    #[test]
    fn rejects_missing_inheritance_and_realtime_projects() -> Result<()> {
        assert_eq!(
            parse_project("fsxattr.xflags = 0x200 []\nfsxattr.projid = 9")?,
            9
        );
        for flags in ["0", "201", "300"] {
            assert!(
                parse_project(&format!(
                    "fsxattr.xflags = 0x{flags} []\nfsxattr.projid = 9"
                ))
                .is_err()
            );
        }
        assert!(parse_project("fsxattr.xflags = 0x200 []\nfsxattr.projid = 0").is_err());
        Ok(())
    }

    #[test]
    fn rejects_soft_or_missing_hard_limits() {
        let mut record = Project {
            id: 9,
            hard_bytes: 16_384,
            hard_inodes: 10,
            soft_bytes: 0,
            soft_inodes: 0,
        };
        assert!(verify_record(&record, 16_384, 10).is_ok());
        record.soft_inodes = 10;
        assert!(verify_record(&record, 16_384, 10).is_err());
        record.soft_inodes = 0;
        record.hard_bytes = 0;
        assert!(verify_record(&record, 16_384, 10).is_err());
    }
}
