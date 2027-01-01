//! Private staging directories for the worker's rootless Podman slots.

use std::{
    fs::{self, File},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{self as rfs, CWD, FlockOperation, Mode, OFlags, ResolveFlags, fchmod, mkdirat, openat2},
    io::Errno,
};

use super::{bind_path, probe, slot_workspace_path};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
const CONFINED: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_XDEV);
// Only the Package root is bound directly into a user namespace that cannot
// map the worker UID. The enclosing slot stays private and is never mounted.
const DIRECTORIES: [(&str, u32); 4] = [
    ("root", 0o777),
    ("input", 0o700),
    ("output", 0o700),
    ("tmp", 0o700),
];

pub(super) struct Workspace {
    build_root: PathBuf,
    root: PathBuf,
    lock: File,
    mount: u64,
    slots: Vec<PathBuf>,
}

impl Workspace {
    pub(super) fn open(build_root: PathBuf, slots: u32) -> Result<Self> {
        let build = open_build_root(&build_root)?;
        let root = build_root.join("podman");
        let lock = open_or_create(&build, "podman", &root, 0o700)?;
        rfs::flock(&lock, FlockOperation::NonBlockingLockExclusive)
            .context("acquire exclusive Podman workspace lock")?;
        Ok(Self {
            slots: (0..slots)
                .map(|slot| slot_workspace_path(&build_root, slot))
                .collect(),
            build_root,
            root,
            mount: mount_id(&lock)?,
            lock,
        })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn path(&self, index: u32) -> Result<&Path> {
        self.slots
            .get(index as usize)
            .map(PathBuf::as_path)
            .context("unknown Podman slot")
    }

    pub(super) fn check(&self) -> Result<()> {
        self.check_root()?;
        check_mounts(&self.root)?;
        for path in &self.slots {
            self.open_slot(path)?;
        }
        Ok(())
    }

    pub(super) fn slot(&self, index: u32) -> Result<&Path> {
        let path = self.path(index)?;
        self.check_root()?;
        check_mounts(path)?;
        self.open_slot(path)?;
        Ok(path)
    }

    fn check_root(&self) -> Result<()> {
        let build = open_build_root(&self.build_root)?;
        let root = open_private(&build, "podman", &self.root, 0o700)?;
        let locked = self.lock.metadata()?;
        let current = root.metadata()?;
        ensure!(
            (locked.dev(), locked.ino()) == (current.dev(), current.ino())
                && mount_id(&root)? == self.mount,
            "Podman workspace directory or mount changed"
        );
        Ok(())
    }

    fn open_slot(&self, path: &Path) -> Result<()> {
        let slot = open_private(&self.lock, slot_name(path)?, path, 0o700)?;
        for (name, mode) in DIRECTORIES {
            open_private(&slot, name, &path.join(name), mode)?;
        }
        Ok(())
    }

    /// Clear this exact slot only. The caller has already verified the
    /// container and its cgroup are gone and holds the slot reservation.
    pub(super) fn reset(&self, index: u32, mut shell: Command) -> Result<()> {
        let path = self.path(index)?;
        self.check_root()?;
        check_mounts(path)?;
        let slot = open_or_create(&self.lock, slot_name(path)?, path, 0o700)?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let name = entry.file_name();
            ensure!(
                DIRECTORIES.iter().any(|(allowed, _)| name == *allowed),
                "unexpected entry in Podman slot: {}",
                entry.path().display()
            );
        }
        let mut nonempty = Vec::new();
        for (name, mode) in DIRECTORIES {
            let leaf = path.join(name);
            open_or_create(&slot, name, &leaf, mode)?;
            if fs::read_dir(&leaf)?.next().transpose()?.is_some() {
                nonempty.push(leaf);
            }
        }
        if !nonempty.is_empty() {
            // GNU find never follows workload symlinks. Also check mounts in
            // the namespace actually running find: -xdev alone does not stop
            // traversal of a bind mount on the same filesystem.
            probe::capture(
                guard(&mut shell, path)
                    .args(["/usr/bin/find", "-P"])
                    .args(&nonempty)
                    .args(["-xdev", "-mindepth", "1", "-delete"]),
                "clear verified Podman staging directories",
            )?;
            for leaf in nonempty {
                ensure!(
                    fs::read_dir(&leaf)?.next().transpose()?.is_none(),
                    "Podman staging directory is not empty: {}",
                    leaf.display()
                );
            }
        }
        Ok(())
    }
}

fn slot_name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .context("invalid Podman slot path")
}

fn open_build_root(path: &Path) -> Result<File> {
    bind_path(path)?;
    let uid = rustix::process::geteuid().as_raw();
    let mut component_path = PathBuf::new();
    for component in path.components() {
        component_path.push(component.as_os_str());
        let meta = fs::symlink_metadata(&component_path)?;
        // A trusted sticky ancestor (such as /tmp) cannot have a
        // worker- or root-owned child renamed by a different user.
        let trusted = if component_path == path {
            meta.uid() == uid && meta.mode() & 0o022 == 0
        } else {
            (meta.uid() == 0 || meta.uid() == uid)
                && (meta.mode() & 0o022 == 0 || meta.mode() & 0o1000 != 0)
        };
        ensure!(
            meta.is_dir() && trusted,
            "untrusted Podman path component {}",
            component_path.display()
        );
    }
    Ok(openat2(
        CWD,
        path,
        DIRECTORY,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .with_context(|| format!("open Podman build root {}", path.display()))?
    .into())
}

fn open_private(parent: &impl AsFd, name: &str, path: &Path, mode: u32) -> Result<File> {
    let dir = openat2(parent, name, DIRECTORY, Mode::empty(), CONFINED)
        .with_context(|| format!("open Podman directory {}", path.display()))?
        .into();
    verify_private(&dir, path, mode)?;
    Ok(dir)
}

fn open_or_create(parent: &impl AsFd, name: &str, path: &Path, mode: u32) -> Result<File> {
    let created = match mkdirat(parent, name, Mode::RWXU) {
        Ok(()) => true,
        Err(Errno::EXIST) => false,
        Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
    };
    let dir: File = openat2(parent, name, DIRECTORY, Mode::empty(), CONFINED)
        .with_context(|| format!("open Podman directory {}", path.display()))?
        .into();
    if created {
        fchmod(&dir, Mode::from_bits_truncate(mode))?;
    }
    verify_private(&dir, path, mode)?;
    Ok(dir)
}

fn verify_private(dir: &File, path: &Path, mode: u32) -> Result<()> {
    let meta = dir.metadata()?;
    ensure!(
        meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o7777 == mode,
        "unexpected ownership or permissions at {}",
        path.display()
    );
    Ok(())
}

fn mount_id(fd: &File) -> Result<u64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))?;
    Ok(info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .context("missing Podman workspace mount ID")?
        .trim()
        .parse()?)
}

fn check_mounts(path: &Path) -> Result<()> {
    reject_nested_mounts(path, &fs::read("/proc/self/mountinfo")?)
}

fn reject_nested_mounts(path: &Path, mounts: &[u8]) -> Result<()> {
    // bind_path only accepts characters that mountinfo prints unescaped.
    let path = path.as_os_str().as_encoded_bytes();
    for entry in mounts
        .split(|&byte| byte == b'\n')
        .filter(|entry| !entry.is_empty())
    {
        let mount = entry
            .split(|&byte| byte == b' ')
            .nth(4)
            .context("missing mount target")?;
        ensure!(
            mount != path
                && !mount
                    .strip_prefix(path)
                    .is_some_and(|suffix| suffix.starts_with(b"/")),
            "nested mount in Podman workspace: {}",
            String::from_utf8_lossy(mount)
        );
    }
    Ok(())
}

pub(super) fn guard<'a>(shell: &'a mut Command, path: &Path) -> &'a mut Command {
    const CHECK_MOUNTS: &str = r#"
while IFS=' ' read -r id parent device root target options; do
    case "$target" in
        "$1"|"$1/"*) printf '%s\n' "nested mount in Podman workspace: $target" >&2; exit 1 ;;
    esac
done </proc/self/mountinfo
shift
exec "$@"
"#;
    shell.args(["-ec", CHECK_MOUNTS, "ubs-workspace"]).arg(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn shell() -> Command {
        probe::timed("/usr/bin/sh")
    }

    #[test]
    fn rejects_symlinked_workspace_and_wrong_modes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let alias = dir.path().join("alias");
        symlink(dir.path(), &alias)?;
        assert!(Workspace::open(alias, 1).is_err());
        symlink(dir.path(), dir.path().join("podman"))?;
        assert!(Workspace::open(dir.path().to_owned(), 1).is_err());
        fs::remove_file(dir.path().join("podman"))?;

        let workspace = Workspace::open(dir.path().to_owned(), 1)?;
        workspace.reset(0, shell())?;
        assert!(workspace.slot(1).is_err());
        let input = workspace.slot(0)?.join("input");
        fs::set_permissions(input, fs::Permissions::from_mode(0o755))?;
        assert!(workspace.slot(0).is_err());
        assert!(workspace.reset(0, shell()).is_err());
        Ok(())
    }

    #[test]
    fn reset_does_not_cross_slots_or_follow_symlinks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let workspace = Workspace::open(dir.path().to_owned(), 2)?;
        workspace.reset(0, shell())?;
        workspace.reset(1, shell())?;
        let a = workspace.slot(0)?.join("root");
        let b = workspace.slot(1)?.join("root");
        fs::write(b.join("output"), b"keep")?;
        symlink(&b, a.join("external-directory"))?;
        fs::create_dir(a.join("subdir"))?;
        fs::write(a.join("subdir/temporary"), b"discard")?;

        workspace.reset(0, shell())?;
        assert!(fs::read_dir(&a)?.next().is_none());
        assert_eq!(fs::read(b.join("output"))?, b"keep");

        fs::remove_dir(&a)?;
        symlink(&b, &a)?;
        assert!(workspace.reset(0, shell()).is_err());
        assert_eq!(fs::read(b.join("output"))?, b"keep");
        Ok(())
    }

    #[test]
    fn refuses_bind_mounts_on_or_below_slot_but_not_siblings() {
        let slot = Path::new("/build/podman/1");
        let base = "21 10 8:4 / /build rw - ext4 /dev/sda4 rw";
        for (target, allowed) in [
            ("/build/podman/10/root", true),
            ("/build/podman/1", false),
            ("/build/podman/1/input/hidden", false),
        ] {
            let mountinfo = format!("{base}\n22 21 8:4 /foreign {target} rw - ext4 /dev/sda4 rw\n");
            assert_eq!(
                reject_nested_mounts(slot, mountinfo.as_bytes()).is_ok(),
                allowed
            );
        }
    }
}
