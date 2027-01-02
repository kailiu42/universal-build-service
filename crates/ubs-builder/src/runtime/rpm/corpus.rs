// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, Metadata},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use prost::Message;
use rpm::{FileFlags, FileType, IndexTag, PackageMetadata};
use ubs_proto::builder::v1::{self, FileRole};

use super::{BootstrapOrder, WorkerControl, bootstrap, order, verify_rpm_artifacts};
use crate::{
    core::{
        tests::{RUN, profile, spec, start},
        validate,
    },
    driver::Cancellation,
};

const DISTROS: [&str; 2] = ["leap", "euler"];
const MOUNTS: [&str; 3] = ["run", "proc", "dev"];
const LOCK_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/corpus");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Bootstrap,
    Artifact(FileRole),
}

struct Fixture<'a> {
    distro: &'a str,
    basename: &'a str,
    sha256: Vec<u8>,
    role: Role,
    path: PathBuf,
}

fn corpus_root() -> Result<PathBuf> {
    env::var_os("UBS_BUILDER_CORPUS")
        .map(PathBuf::from)
        .context("set UBS_BUILDER_CORPUS to the directory populated by tests/corpus/fetch.sh")
}

fn lock_rows<'a>(lock: &'a str, set: &str, root: &Path) -> Result<Vec<Fixture<'a>>> {
    lock.lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let (Some(sha256), Some(row_set), Some(distro), Some(role), Some(url), None) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                bail!("malformed corpus lock row: {line}");
            };
            ensure!(
                row_set == set && DISTROS.contains(&distro) && sha256.len() == 64,
                "invalid corpus lock row: {line}"
            );
            let role = match role {
                "bootstrap" => Role::Bootstrap,
                "source" => Role::Artifact(FileRole::SourcePackage),
                "main" => Role::Artifact(FileRole::MainPackage),
                "package" => Role::Artifact(FileRole::Package),
                _ => bail!("invalid corpus role: {line}"),
            };
            let basename = url.rsplit('/').next().context("missing RPM basename")?;
            ensure!(basename.ends_with(".rpm"), "invalid corpus RPM: {line}");
            Ok(Fixture {
                distro,
                basename,
                sha256: hex::decode(sha256)?,
                role,
                path: root.join(distro).join(basename),
            })
        })
        .collect()
}

impl Fixture<'_> {
    fn metadata(&self) -> Result<PackageMetadata> {
        // Use the RPM crate independently of the production bounded header reader.
        PackageMetadata::open(&self.path)
            .with_context(|| format!("read corpus RPM {}", self.path.display()))
    }

    fn copy_to(&self, destination: &Path) -> Result<u64> {
        fs::copy(&self.path, destination)
            .with_context(|| format!("copy corpus RPM {}", self.path.display()))
    }
}

fn nevra(basename: &str, metadata: &PackageMetadata) -> Result<v1::Nevra> {
    let (nvr, arch) = basename
        .strip_suffix(".rpm")
        .and_then(|name| name.rsplit_once('.'))
        .context("RPM filename has no architecture")?;
    let (nv, release) = nvr
        .rsplit_once('-')
        .context("RPM filename has no release")?;
    let (name, version) = nv.rsplit_once('-').context("RPM filename has no version")?;
    let epoch = match metadata.get_epoch() {
        Ok(epoch) => Some(epoch.to_string()),
        Err(rpm::Error::TagNotFound(_)) => None,
        Err(error) => return Err(error.into()),
    };
    Ok(v1::Nevra {
        name: name.into(),
        version: Some(version.into()),
        release: Some(release.into()),
        arch: Some(arch.into()),
        epoch,
    })
}

#[test]
#[ignore = "needs UBS_BUILDER_CORPUS"]
fn real_bootstrap_payloads() -> Result<()> {
    let root = corpus_root()?;
    let (set, lock) = match env::var("UBS_BUILDER_CORPUS_SET").as_deref() {
        Err(env::VarError::NotPresent) | Ok("curated") => ("curated", "rpms.lock"),
        Ok("full") => ("full", "full.lock"),
        other => bail!("invalid UBS_BUILDER_CORPUS_SET: {other:?}"),
    };
    let lock = fs::read_to_string(Path::new(LOCK_DIR).join(lock))?;
    let rows = lock_rows(&lock, set, &root)?;
    for distro in DISTROS {
        let mut fixtures: Vec<_> = rows
            .iter()
            .filter(|row| row.distro == distro && row.role == Role::Bootstrap)
            .collect();
        // Don't accidentally get the usrmerge provider first just from lock order.
        fixtures.sort_by_key(|row| row.basename.starts_with("filesystem-"));
        extract_distribution(distro, &fixtures, set == "curated")
            .with_context(|| format!("{distro} {set} bootstrap corpus"))?;
    }
    Ok(())
}

fn extract_distribution(distro: &str, fixtures: &[&Fixture<'_>], curated: bool) -> Result<()> {
    ensure!(!fixtures.is_empty(), "no bootstrap fixtures");
    let work = tempfile::tempdir()?;
    let root = work.path().canonicalize()?.join("root");
    let objects = work.path().join("objects");
    fs::create_dir(&root)?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o750))?;
    let root_before = fs::metadata(&root)?;
    let mut mounts = Vec::new();
    for mount in MOUNTS {
        let path = root.join(mount);
        fs::create_dir(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750))?;
        mounts.push((fs::metadata(&path)?, path));
    }
    fs::create_dir(&objects)?;

    let mut spec = spec();
    let inputs = spec
        .inputs
        .as_mut()
        .context("missing fixture build inputs")?;
    let mut dependencies = Vec::with_capacity(fixtures.len());
    let mut headers = Vec::with_capacity(fixtures.len());
    let mut offset = 1;
    for (id, fixture) in (2..).zip(fixtures) {
        let metadata = fixture.metadata()?;
        let nevra = nevra(fixture.basename, &metadata)?;
        let size_bytes = fixture.copy_to(&objects.join(format!("{id}.rpm")))?;
        inputs.objects.push(v1::Blob {
            id,
            disk_offset: offset,
            size_bytes,
            sha256: fixture.sha256.clone(),
        });
        offset += size_bytes;
        dependencies.push(v1::Dependency {
            object_id: id,
            nevra: Some(nevra),
            flags: Some(v1::DependencyFlags {
                preinstall: Some(true),
                ..Default::default()
            }),
            origin: inputs.source_origin.clone(),
            ..Default::default()
        });
        headers.push(metadata);
    }
    inputs.dependencies = Some(v1::DependencyList {
        entries: dependencies,
    });

    let spec = validate(&start(spec.encode_to_vec()), RUN, &profile(), offset)?;
    let order = bootstrap(
        &spec,
        &root,
        work.path(),
        &WorkerControl::new(&Cancellation::default()),
    )
    .with_context(|| {
        format!(
            "bootstrap object IDs: {:?}",
            fixtures
                .iter()
                .enumerate()
                .map(|(i, row)| (i + 2, row.basename))
                .collect::<Vec<_>>()
        )
    })?;

    let filesystem = package_index(&headers, "filesystem")?;
    assert!(order.packages[filesystem].provides_usrmerge_links);
    for (alias, target) in [
        ("bin", "usr/bin"),
        ("sbin", "usr/sbin"),
        ("lib", "usr/lib"),
        ("lib64", "usr/lib64"),
    ] {
        assert_eq!(
            fs::read_link(root.join(alias))?.as_os_str(),
            target,
            "{alias}"
        );
    }
    let filesystem_inventory = headers[filesystem].get_file_entries()?;
    // Both distributions declare /var/run as a ghost symlink: native
    // installation may create it, but filesystem's CPIO must not.
    let var_run = filesystem_inventory
        .iter()
        .find(|entry| entry.path() == Path::new("/var/run"))
        .context("filesystem header is missing /var/run")?;
    assert!(var_run.flags().contains(FileFlags::GHOST));
    assert_eq!(var_run.file_type(), FileType::SymbolicLink);
    assert_eq!(var_run.linkto(), Some("../run"));
    for mount in ["/run", "/dev"] {
        assert!(
            filesystem_inventory.iter().any(|entry| {
                entry.file_type() == FileType::Dir
                    && !entry.flags().contains(FileFlags::GHOST)
                    && entry.path() == Path::new(mount)
            }),
            "filesystem must ship the {mount} mount directory"
        );
    }
    assert!(fs::metadata(root.join("bin/bash"))?.is_file());
    if distro == "euler" {
        assert!(
            filesystem_inventory.iter().any(|entry| {
                entry.file_type() == FileType::Dir && entry.path() == Path::new("/")
            }),
            "the openEuler filesystem fixture must exercise the root directory entry"
        );
        // glibc really ships this as /lib64/libc.so.6. It would occupy a
        // nonempty /lib64 directory if unpacked before the provider's alias.
        let glibc = package_index(&headers, "glibc")?;
        assert!(
            headers[glibc].get_file_entries()?.iter().any(|entry| {
                entry.file_type() == FileType::Regular
                    && entry.path() == Path::new("/lib64/libc.so.6")
            }),
            "openEuler glibc no longer exercises a usrmerge alias"
        );
        assert!(fs::symlink_metadata(root.join("usr/lib64/libc.so.6"))?.is_file());
    }
    let anchor = if curated {
        if distro == "euler" {
            assert_filecaps_not_extracted(&root, &headers, "policycoreutils", "/usr/bin/newrole")?;
        } else {
            assert_filecaps_not_extracted(&root, &headers, "wireshark", "/usr/bin/dumpcap")?;
        }
        assert_same_inode(
            &root,
            "usr/share/zoneinfo/Etc/UTC",
            "usr/share/zoneinfo/UTC",
        )?;
        if distro == "euler" {
            assert_same_inode(
                &root,
                "usr/share/terminfo/E/Eterm",
                "usr/share/terminfo/E/Eterm-color",
            )?;
        }
        let (consumer, provider) = if distro == "euler" {
            ("bash", "filesystem")
        } else {
            ("glibc-locale-base", "glibc")
        };
        Some((
            package_index(&headers, consumer)?,
            package_index(&headers, provider)?,
        ))
    } else {
        None
    };
    assert_transaction_order(&order, fixtures, anchor)?;
    assert_unchanged_dir(&root_before, &root)?;

    // openEuler has actual descendants under /run in addition to the mount
    // directory itself. Check that the curated corpus exercises that path.
    assert_inventory(&root, &headers, &order, curated && distro == "euler")?;
    for (before, path) in mounts {
        assert_unchanged_dir(&before, &path)?;
        assert!(
            fs::read_dir(&path)?.next().is_none(),
            "payload under {}",
            path.display()
        );
    }
    Ok(())
}

fn assert_filecaps_not_extracted(
    root: &Path,
    headers: &[PackageMetadata],
    package: &str,
    path: &str,
) -> Result<()> {
    let entries = headers[package_index(headers, package)?].get_file_entries()?;
    let entry = entries
        .iter()
        .find(|entry| entry.path() == Path::new(path))
        .with_context(|| format!("{package} fixture is missing {path}"))?;
    assert!(
        entry.caps().is_some_and(|caps| !caps.is_empty()),
        "{package} fixture is missing file capabilities for {path}"
    );
    let extracted = root.join(Path::new(path).strip_prefix("/")?);
    assert!(fs::symlink_metadata(&extracted)?.is_file());
    assert_eq!(
        rustix::fs::lgetxattr_query(&extracted, "security.capability"),
        Err(rustix::io::Errno::NODATA),
        "only the native package transaction may install file capabilities on {path}"
    );
    Ok(())
}

fn package_index(headers: &[PackageMetadata], name: &str) -> Result<usize> {
    headers
        .iter()
        .position(|header| header.get_name().ok() == Some(name))
        .with_context(|| format!("missing {name} fixture"))
}

fn assert_unchanged_dir(before: &Metadata, path: &Path) -> Result<()> {
    let after = fs::symlink_metadata(path)?;
    let identity = |meta: &Metadata| (meta.dev(), meta.ino(), meta.uid(), meta.gid(), meta.mode());
    assert_eq!(identity(before), identity(&after), "{}", path.display());
    Ok(())
}

fn assert_same_inode(root: &Path, first: &str, second: &str) -> Result<()> {
    let identity = |path: &str| -> Result<_> {
        let info = fs::symlink_metadata(root.join(path))?;
        assert!(info.is_file(), "{path} is not a regular file");
        Ok((info.dev(), info.ino()))
    };
    assert_eq!(identity(first)?, identity(second)?, "{first} and {second}");
    Ok(())
}

fn assert_transaction_order(
    order: &BootstrapOrder,
    fixtures: &[&Fixture<'_>],
    anchor: Option<(usize, usize)>,
) -> Result<()> {
    let n = fixtures.len();
    let mut position = vec![usize::MAX; n];
    for (rank, &package) in order.transaction.iter().enumerate() {
        assert_eq!(
            position[package],
            usize::MAX,
            "duplicate package in transaction"
        );
        position[package] = rank;
    }
    assert_eq!(
        order.transaction.len(),
        n,
        "missing packages in transaction"
    );
    let requires = order::prerequisites(&order.packages, &vec![true; n], &|| Ok(()))?;
    if let Some((consumer, provider)) = anchor {
        assert!(
            requires[consumer].contains(&provider),
            "{} must require {}",
            fixtures[consumer].basename,
            fixtures[provider].basename
        );
    }

    // The native transaction owns the cycle-blocked tail. Peel sinks of the
    // requires graph to identify the acyclic prefix without using spec.order().
    let mut in_prefix = vec![false; n];
    loop {
        let mut changed = false;
        for (package, needs) in requires.iter().enumerate() {
            if !in_prefix[package] && needs.iter().all(|&index| in_prefix[index]) {
                in_prefix[package] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let prefix_len = in_prefix.iter().filter(|&&yes| yes).count();
    for (package, needs) in requires.iter().enumerate() {
        let name = fixtures[package].basename;
        assert_eq!(position[package] < prefix_len, in_prefix[package], "{name}");
        if in_prefix[package] {
            for &provider in needs {
                assert!(
                    position[provider] < position[package],
                    "{name} must follow its prerequisite {}",
                    fixtures[provider].basename
                );
            }
        }
    }
    Ok(())
}

struct ExpectedFile<'a> {
    owner: usize,
    source: &'a str,
    mode: u32,
    kind: ExpectedKind,
}

enum ExpectedKind {
    Dir,
    Regular { size: u64, device: u32, inode: u32 },
    Symlink(PathBuf),
}

fn mount_member(path: &Path) -> bool {
    MOUNTS.iter().any(|mount| path.starts_with(mount))
}

fn expected_target(parent: &Path, target: &str) -> PathBuf {
    if let Some(target) = target.strip_prefix('/') {
        let mut relative = PathBuf::new();
        for _ in parent.components() {
            relative.push("..");
        }
        let target = target.trim_start_matches('/');
        if !target.is_empty() {
            relative.push(target);
        }
        if relative.as_os_str().is_empty() {
            relative.push(".");
        }
        relative
    } else {
        PathBuf::from(target)
    }
}

fn assert_inventory(
    root: &Path,
    headers: &[PackageMetadata],
    order: &BootstrapOrder,
    require_mount_child: bool,
) -> Result<()> {
    let mut files = BTreeMap::new();
    let mut directory_aliases = BTreeSet::new();
    let mut has_run_payload = false;
    // Shared directory metadata reflects the last package to write it, and
    // directory members can address the same directory via usrmerge aliases.
    for owner in [true, false].into_iter().flat_map(|provider| {
        order
            .payloads
            .iter()
            .copied()
            .filter(move |&i| order.packages[i].provides_usrmerge_links == provider)
    }) {
        let metadata = &headers[owner];
        let name = metadata.get_name()?;
        let entries = metadata.get_file_entries()?;
        if entries.is_empty() {
            continue;
        }
        let devices = metadata
            .header
            .get_entry_data_as_u32_array(IndexTag::RPMTAG_FILEDEVICES)?;
        let inodes = metadata
            .header
            .get_entry_data_as_u32_array(IndexTag::RPMTAG_FILEINODES)?;
        ensure!(
            entries.len() == devices.len() && entries.len() == inodes.len(),
            "inconsistent device or inode inventory in {name}"
        );
        for ((entry, device), inode) in entries.iter().zip(devices).zip(inodes) {
            if entry.flags().contains(FileFlags::GHOST) {
                continue;
            }
            let relative = entry.path();
            let relative = relative.strip_prefix("/")?;
            if relative.starts_with("run") && relative != Path::new("run") {
                has_run_payload = true;
            }
            if relative.as_os_str().is_empty() || mount_member(relative) {
                continue;
            }
            let parent = relative.parent().context("inventory path has no parent")?;
            let parent = root
                .join(parent)
                .canonicalize()
                .with_context(|| format!("{name}: resolve parent of {}", relative.display()))?;
            let parent = parent.strip_prefix(root)?;
            let path = parent.join(relative.file_name().context("missing inventory basename")?);
            if mount_member(&path) {
                continue;
            }

            let mode = u32::from(entry.permissions());
            let (path, mode, kind) = match entry.file_type() {
                FileType::Dir => {
                    let absolute = root.join(&path);
                    if fs::symlink_metadata(&absolute)
                        .with_context(|| format!("{name}: missing directory {}", path.display()))?
                        .is_symlink()
                    {
                        directory_aliases.insert(path);
                    }
                    let resolved = absolute.canonicalize()?;
                    let resolved = resolved.strip_prefix(root)?;
                    if resolved.as_os_str().is_empty() || mount_member(resolved) {
                        continue;
                    }
                    // Bootstrap keeps owner access and stickiness, not setgid/setuid.
                    (
                        resolved.to_path_buf(),
                        (mode & 0o1777) | 0o700,
                        ExpectedKind::Dir,
                    )
                }
                FileType::Regular => (
                    path,
                    mode & 0o777,
                    ExpectedKind::Regular {
                        size: entry.size() as u64,
                        device,
                        inode,
                    },
                ),
                FileType::SymbolicLink => (
                    path,
                    0o777,
                    ExpectedKind::Symlink(expected_target(
                        parent,
                        entry.linkto().context("missing symlink target")?,
                    )),
                ),
                kind => bail!("{name}: unexpected type {kind:?} for {}", path.display()),
            };
            files.insert(
                path,
                ExpectedFile {
                    owner,
                    source: name,
                    mode,
                    kind,
                },
            );
        }
    }

    for path in directory_aliases {
        assert!(
            matches!(
                files.get(&path).map(|file| &file.kind),
                Some(ExpectedKind::Symlink(_))
            ),
            "unexpected directory alias {}",
            path.display()
        );
    }
    let mut hardlinks = BTreeMap::new();
    let mut witnessed_hardlink = false;
    for (path, expected) in files {
        let source = expected.source;
        let actual_path = root.join(&path);
        let actual = fs::symlink_metadata(&actual_path)
            .with_context(|| format!("{source}: missing payload {}", path.display()))?;
        let label = || format!("{source}: {}", path.display());
        assert_eq!(actual.mode() & 0o7777, expected.mode, "{}", label());
        match expected.kind {
            ExpectedKind::Dir => assert!(actual.is_dir(), "not a directory: {}", label()),
            ExpectedKind::Symlink(target) => {
                assert!(actual.is_symlink(), "not a symlink: {}", label());
                assert_eq!(
                    fs::read_link(actual_path)?.as_os_str(),
                    target.as_os_str(),
                    "{}",
                    label()
                );
            }
            ExpectedKind::Regular {
                size,
                device,
                inode,
            } => {
                assert!(actual.is_file(), "not a regular file: {}", label());
                assert_eq!(actual.len(), size, "{}", label());
                let identity = (actual.dev(), actual.ino());
                if let Some(old) = hardlinks.insert((expected.owner, device, inode), identity) {
                    assert_eq!(old, identity, "lost RPM hardlink: {}", label());
                    witnessed_hardlink = true;
                }
            }
        }
    }
    assert!(witnessed_hardlink, "no payload hardlink group checked");
    if require_mount_child {
        assert!(has_run_payload, "no non-ghost payload member below /run");
    }
    Ok(())
}

#[test]
#[ignore = "needs UBS_BUILDER_CORPUS"]
fn real_rpm_artifact_manifests() -> Result<()> {
    let root = corpus_root()?;
    let lock = fs::read_to_string(Path::new(LOCK_DIR).join("rpms.lock"))?;
    let rows = lock_rows(&lock, "curated", &root)?;
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for row in &rows {
        let Role::Artifact(role) = row.role else {
            continue;
        };
        let metadata = row.metadata()?;
        let source_rpm = if role == FileRole::SourcePackage {
            row.basename.into()
        } else {
            metadata.get_source_rpm()?.to_owned()
        };
        groups
            .entry((row.distro, source_rpm))
            .or_default()
            .push((row, role));
    }

    let mut roles_exercised = BTreeSet::new();
    let mut checked_leap_zlib = false;
    for ((distro, source_rpm), group) in groups {
        let has_main = verify_manifest_group(&group)
            .with_context(|| format!("{distro} artifacts built from {source_rpm}"))?;
        roles_exercised.insert((distro, has_main));
        if distro == "leap" && source_rpm.starts_with("zlib-") {
            assert!(
                !has_main && group.len() >= 3,
                "Leap zlib must produce multiple binaries without a same-name main package"
            );
            checked_leap_zlib = true;
        }
    }
    for distro in DISTROS {
        for has_main in [false, true] {
            assert!(
                roles_exercised.contains(&(distro, has_main)),
                "{distro} is missing a manifest group with has_main={has_main}"
            );
        }
    }
    assert!(checked_leap_zlib, "missing Leap zlib artifacts");
    Ok(())
}

fn verify_manifest_group(group: &[(&Fixture<'_>, FileRole)]) -> Result<bool> {
    let staging = tempfile::tempdir()?;
    let staging = staging.path();
    let mut manifest = v1::Manifest::default();
    for (id, (row, role)) in (1..).zip(group) {
        manifest.files.push(v1::FileEntry {
            id,
            relative_name: row.basename.into(),
            size_bytes: row.copy_to(&staging.join(row.basename))?,
            sha256: row.sha256.clone(),
            role: *role as i32,
            ..Default::default()
        });
    }
    verify_rpm_artifacts(staging, &manifest)?;
    let has_main = manifest
        .files
        .iter()
        .any(|entry| entry.role == FileRole::MainPackage as i32);
    let (role, wrong_role) = if has_main {
        (FileRole::MainPackage, FileRole::Package)
    } else {
        (FileRole::Package, FileRole::MainPackage)
    };
    let binary = manifest
        .files
        .iter()
        .position(|entry| entry.role == role as i32)
        .context("fixture group has no binary RPM")?;
    manifest.files[binary].role = wrong_role as i32;
    let error = verify_rpm_artifacts(staging, &manifest).expect_err("wrong role accepted");
    assert_eq!(
        error.to_string(),
        format!(
            "staged RPM role disagrees with header: {:?}",
            manifest.files[binary].relative_name
        )
    );

    let entry = &mut manifest.files[binary];
    entry.role = role as i32;
    let wrong_name = format!("wrong-{}", entry.relative_name);
    fs::rename(
        staging.join(&entry.relative_name),
        staging.join(&wrong_name),
    )?;
    entry.relative_name = wrong_name;
    let error = verify_rpm_artifacts(staging, &manifest).expect_err("wrong filename accepted");
    assert_eq!(
        error.to_string(),
        format!(
            "staged RPM name disagrees with header: {:?}",
            manifest.files[binary].relative_name
        )
    );
    Ok(has_main)
}
