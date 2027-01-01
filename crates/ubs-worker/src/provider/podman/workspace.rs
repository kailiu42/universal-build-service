//! Private staging directories for the worker's rootless Podman slots.

use std::{
    fs::{self, File},
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{CWD, Mode, OFlags, ResolveFlags, fchmod, mkdirat, openat2},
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

    pub(super) fn check(&self) -> Result<()> {
        let root = self.open_root()?;
        check_mounts(&self.root)?;
        for path in &self.slots {
            Self::open_slot(&root, path)?;
        }
        Ok(())
    }

    pub(super) fn slot(&self, index: u32) -> Result<&Path> {
        let path = self.path(index)?;
        let root = self.open_root()?;
        check_mounts(path)?;
        Self::open_slot(&root, path)?;
        Ok(path)
    }

    fn open_root(&self) -> Result<File> {
        check_build_root(&self.build_root, &self.locked_root)?;
        open_private(&self.locked_root, "podman", &self.root, 0o700)
    }

    fn open_slot(root: &File, path: &Path) -> Result<()> {
        let slot = open_private(root, slot_name(path)?, path, 0o700)?;
        for (name, mode) in DIRECTORIES {
            open_private(&slot, name, &path.join(name), mode)?;
        }
        Ok(())
    }

    /// Clear this exact slot only. The caller has already verified the
    /// container and its cgroup are gone and holds the slot reservation.
    pub(super) fn reset(&self, index: u32, mut shell: Command) -> Result<()> {
        let path = self.path(index)?;
        let root = self.open_root()?;
        check_mounts(path)?;
        let slot = open_or_create(&root, slot_name(path)?, path, 0o700)?;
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
        workspace.reset(0, shell())?;
        let result = workspace.slot(0)?.join("root/result");
        fs::write(&result, b"result")?;
        workspace.reset(0, shell())?;
        assert!(!result.exists());
        Ok(())
    }

    #[test]
    fn refuses_to_clean_a_replaced_build_root() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("worker");
        fs::create_dir(&root)?;
        let original = open_workspace(&root, 1)?;
        original.reset(0, shell())?;
        fs::rename(&root, dir.path().join("original"))?;
        fs::create_dir(&root)?;
        let replacement = open_workspace(&root, 1)?;
        replacement.reset(0, shell())?;
        let result = replacement.slot(0)?.join("root/result");
        fs::write(&result, b"keep")?;
        assert!(original.reset(0, shell()).is_err());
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
        let workspace = open_workspace(dir.path(), 2)?;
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
