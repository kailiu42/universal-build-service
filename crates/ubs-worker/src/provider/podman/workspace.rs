//! Private staging directories for the worker's rootless Podman slots.
//!
//! Host slot trees contain only private staging data. Shared directories are
//! not mounted into these trees; container binds do not propagate back into
//! them. `find -xdev` stays on one filesystem but does not stop same-filesystem
//! bind mounts, so recursive cleanup relies on this invariant.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{CWD, Dir, Mode, OFlags, ResolveFlags, fchmod, mkdirat, openat2},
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
    locked_root: File,
    slots: Vec<PathBuf>,
}

impl Workspace {
    pub(super) fn open(build_root: PathBuf, locked_root: File, slots: u32) -> Result<Self> {
        bind_path(&build_root)?;
        check_build_root(&build_root, &locked_root)?;
        let root = build_root.join("podman");
        open_or_create(&locked_root, "podman", &root, 0o700)?;
        Ok(Self {
            slots: (0..slots)
                .map(|slot| slot_workspace_path(&build_root, slot))
                .collect(),
            build_root,
            root,
            locked_root,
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

    pub(super) fn check(&self, occupied: impl Fn(u32) -> bool) -> Result<()> {
        let root = self.open_root()?;
        for (index, path) in (0..).zip(&self.slots) {
            let slot = Self::open_slot(&root, path)?;
            // A reserved slot can be between deletion and recreation.
            if !occupied(index) {
                Self::check_layout(&slot, path)?;
            }
        }
        Ok(())
    }

    pub(super) fn slot(&self, index: u32) -> Result<&Path> {
        let path = self.path(index)?;
        let root = self.open_root()?;
        let slot = Self::open_slot(&root, path)?;
        Self::check_layout(&slot, path)?;
        Ok(path)
    }

    pub(super) fn yocto_work(&self, index: u32) -> Result<PathBuf> {
        let path = self.path(index)?;
        let root = self.open_root()?;
        let slot = Self::open_slot(&root, path)?;
        Self::check_layout(&slot, path)?;
        let work = path.join("root/yocto");
        // O_PATH also works before ownership of this directory is restored.
        openat2(
            &slot,
            "root/yocto",
            DIRECTORY | OFlags::PATH,
            Mode::empty(),
            CONFINED,
        )
        .with_context(|| format!("open Yocto output directory {}", work.display()))?;
        Ok(work)
    }

    fn open_root(&self) -> Result<File> {
        check_build_root(&self.build_root, &self.locked_root)?;
        open_private(&self.locked_root, "podman", &self.root, 0o700)
    }

    fn open_slot(root: &File, path: &Path) -> Result<File> {
        open_private(root, slot_name(path)?, path, 0o700)
    }

    fn check_layout(slot: &File, path: &Path) -> Result<()> {
        for (name, mode) in DIRECTORIES {
            open_private(slot, name, &path.join(name), mode)?;
        }
        Ok(())
    }

    /// Clear this exact slot only. The caller has already verified the
    /// container and its cgroup are gone and holds the slot reservation.
    pub(super) fn reset(&self, index: u32, mut find: Command) -> Result<()> {
        let path = self.path(index)?;
        let root = self.open_root()?;
        let slot = open_or_create(&root, slot_name(path)?, path, 0o700)?;
        if !is_empty(&slot)? {
            // Clean from the verified outer directory: descendants may have
            // been replaced or left with ownership in the container userns.
            probe::capture(
                find.arg("-P")
                    .arg(path)
                    .args(["-xdev", "-mindepth", "1", "-delete"]),
                "clear verified Podman slot",
            )?;
            ensure!(
                is_empty(&slot)?,
                "Podman slot is not empty: {}",
                path.display()
            );
        }
        for (name, mode) in DIRECTORIES {
            open_or_create(&slot, name, &path.join(name), mode)?;
        }
        Ok(())
    }
}

fn is_empty(dir: &File) -> Result<bool> {
    for entry in Dir::read_from(dir)? {
        if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
            return Ok(false);
        }
    }
    Ok(true)
}

fn slot_name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .context("invalid Podman slot path")
}

fn check_build_root(path: &Path, locked_root: &File) -> Result<()> {
    // Absolute paths are used for container mounts and cleanup. Ensure they
    // still lead to the build root locked by the daemon.
    let current = File::from(
        openat2(
            CWD,
            path,
            DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .with_context(|| format!("open Podman build root {}", path.display()))?,
    )
    .metadata()?;
    let locked = locked_root.metadata()?;
    ensure!(
        (locked.dev(), locked.ino()) == (current.dev(), current.ino())
            && current.uid() == rustix::process::geteuid().as_raw()
            && current.mode() & 0o022 == 0,
        "Podman build root changed or is not private: {}",
        path.display()
    );
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    fn find() -> Command {
        probe::timed("/usr/bin/find")
    }

    fn open_workspace(path: &Path, slots: u32) -> Result<Workspace> {
        let root = File::open(path)?;
        root.try_lock()?;
        Workspace::open(path.to_owned(), root, slots)
    }

    #[test]
    fn opens_private_build_root_beneath_shared_parent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let parent = dir.path().join("shared");
        fs::create_dir(&parent)?;
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o775))?;
        let root = parent.join("worker");
        fs::create_dir(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        let workspace = open_workspace(&root, 1)?;
        workspace.reset(0, find())?;
        workspace.check(|_| false)?;
        Ok(())
    }

    #[test]
    fn refuses_to_clean_a_replaced_build_root() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("worker");
        fs::create_dir(&root)?;
        let original = open_workspace(&root, 1)?;
        original.reset(0, find())?;
        fs::rename(&root, dir.path().join("original"))?;
        fs::create_dir(&root)?;
        let replacement = open_workspace(&root, 1)?;
        replacement.reset(0, find())?;
        let result = replacement.slot(0)?.join("root/result");
        fs::write(&result, b"keep")?;
        assert!(original.reset(0, find()).is_err());
        assert_eq!(fs::read(result)?, b"keep");
        Ok(())
    }

    #[test]
    fn rejects_symlinked_workspace_and_wrong_modes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let alias = dir.path().join("alias");
        symlink(dir.path(), &alias)?;
        assert!(open_workspace(&alias, 1).is_err());
        symlink(dir.path(), dir.path().join("podman"))?;
        assert!(open_workspace(dir.path(), 1).is_err());
        fs::remove_file(dir.path().join("podman"))?;

        let workspace = open_workspace(dir.path(), 1)?;
        symlink(dir.path(), workspace.path(0)?)?;
        assert!(workspace.reset(0, find()).is_err());
        fs::remove_file(workspace.path(0)?)?;
        workspace.reset(0, find())?;
        assert!(workspace.slot(1).is_err());
        assert!(workspace.reset(1, find()).is_err());
        fs::set_permissions(workspace.path(0)?, fs::Permissions::from_mode(0o755))?;
        assert!(workspace.slot(0).is_err());
        assert!(workspace.reset(0, find()).is_err());
        Ok(())
    }

    #[test]
    fn host_check_validates_only_the_outer_directory_of_an_occupied_slot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let workspace = open_workspace(dir.path(), 2)?;
        workspace.reset(0, find())?;
        workspace.reset(1, find())?;
        let slot = workspace.slot(1)?;
        fs::remove_dir(slot.join("input"))?;
        workspace.check(|index| index == 1)?;
        assert!(workspace.check(|_| false).is_err());
        assert!(workspace.slot(1).is_err());
        fs::set_permissions(slot, fs::Permissions::from_mode(0o755))?;
        assert!(workspace.check(|index| index == 1).is_err());
        Ok(())
    }

    #[test]
    fn reset_recreates_empty_layout_without_crossing_slots_or_following_symlinks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let workspace = open_workspace(dir.path(), 2)?;
        workspace.reset(0, find())?;
        workspace.reset(1, find())?;
        let a = workspace.slot(0)?;
        let neighbor = workspace.slot(1)?.join("root/result");
        let outside = dir.path().join("outside");
        fs::create_dir(&outside)?;
        fs::write(outside.join("result"), b"outside")?;
        fs::write(&neighbor, b"neighbor")?;
        fs::write(a.join("leftover"), b"discard")?;
        fs::create_dir(a.join("input/nested"))?;
        fs::write(a.join("input/nested/temporary"), b"discard")?;
        symlink(&outside, a.join("input/nested/external-directory"))?;
        fs::remove_dir(a.join("root"))?;
        symlink(&outside, a.join("root"))?;
        fs::set_permissions(a.join("output"), fs::Permissions::from_mode(0o755))?;

        for _ in 0..2 {
            workspace.reset(0, find())?;
            assert_eq!(fs::metadata(a)?.mode() & 0o7777, 0o700);
            let mut names = fs::read_dir(a)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<std::io::Result<Vec<_>>>()?;
            names.sort_unstable();
            assert_eq!(names, ["input", "output", "root", "tmp"]);
            for (name, mode) in [
                ("root", 0o777),
                ("input", 0o700),
                ("output", 0o700),
                ("tmp", 0o700),
            ] {
                let leaf = a.join(name);
                let metadata = leaf.symlink_metadata()?;
                assert!(metadata.is_dir());
                assert_eq!(metadata.mode() & 0o7777, mode);
                assert!(fs::read_dir(leaf)?.next().is_none());
            }
            assert_eq!(fs::read(&neighbor)?, b"neighbor");
            assert_eq!(fs::read(outside.join("result"))?, b"outside");
        }
        Ok(())
    }

    #[test]
    fn reset_refuses_to_recreate_layout_when_cleanup_fails() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let workspace = open_workspace(dir.path(), 1)?;
        workspace.reset(0, find())?;
        let slot = workspace.slot(0)?;
        let residue = slot.join("leftover");
        fs::write(&residue, b"keep")?;
        fs::remove_dir(slot.join("input"))?;
        for command in ["/usr/bin/false", "/usr/bin/true"] {
            assert!(workspace.reset(0, probe::timed(command)).is_err());
            assert_eq!(fs::read(&residue)?, b"keep");
            assert!(!slot.join("input").exists());
        }
        Ok(())
    }

    #[test]
    fn refuses_symlinked_yocto_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let workspace = open_workspace(dir.path(), 1)?;
        workspace.reset(0, find())?;
        let work = workspace.slot(0)?.join("root/yocto");
        symlink(dir.path(), &work)?;
        assert!(workspace.yocto_work(0).is_err());
        fs::remove_file(&work)?;
        fs::create_dir(&work)?;
        assert_eq!(workspace.yocto_work(0)?, work);
        Ok(())
    }
}
