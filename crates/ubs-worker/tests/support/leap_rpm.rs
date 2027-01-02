// SPDX-License-Identifier: Apache-2.0

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};

use super::{
    rpm::{Repository, Rpm, header_query},
    storage::LockedBinary,
};
use crate::fixture::{ARCH, IMAGE, LOCK, bootstrap_payload, docker, mount_readonly};

const REPOSITORY: Repository = Repository {
    project: "openSUSE:Leap:16.0",
    name: "standard",
};

pub(super) struct BootRpm<'a> {
    pub(super) path: &'a Path,
    pub(super) sha256: &'a str,
    pub(super) name: &'a str,
    pub(super) filename: &'a str,
}

fn fixture_cache() -> Result<PathBuf> {
    fs::canonicalize(
        std::env::var_os("UBS_LEAP_PATCH_FIXTURE").context("set UBS_LEAP_PATCH_FIXTURE")?,
    )
    .context("resolve UBS_LEAP_PATCH_FIXTURE")
}

pub(super) fn patch_srpm() -> Result<(PathBuf, &'static str, String)> {
    let row = LOCK
        .lines()
        .find(|row| row.ends_with(" src"))
        .context("missing locked Leap patch SRPM")?;
    let mut fields = row.split_ascii_whitespace();
    let [
        Some(sha256),
        Some("patch"),
        _,
        Some(version),
        Some(release),
        Some("src"),
        None,
    ] = std::array::from_fn(|_| fields.next())
    else {
        anyhow::bail!("invalid locked Leap patch SRPM row: {row}");
    };
    let version_release = format!("{version}-{release}");
    let path = fixture_cache()?.join(format!("patch-{version_release}.src.rpm"));
    Ok((path, sha256, version_release))
}

pub(super) fn locked_rpms(boot: Option<BootRpm<'_>>) -> Result<(Vec<LockedBinary>, String)> {
    let cache = fixture_cache()?;
    let mut container = docker();
    mount_readonly(&mut container, &cache, "/rpms")?;
    if let Some(boot) = &boot {
        mount_readonly(&mut container, boot.path, "/project-boot.rpm")?;
    }
    container.args(["--entrypoint", "/usr/bin/rpm", IMAGE]);
    header_query(&mut container);
    let mut rpms = Vec::new();
    for line in LOCK.lines() {
        let mut columns = line.split_ascii_whitespace();
        let [
            Some(sha256),
            Some(name),
            Some(epoch),
            Some(version),
            Some(release),
            Some(arch),
            None,
        ] = std::array::from_fn(|_| columns.next())
        else {
            anyhow::bail!("malformed Leap RPM lock row: {line}");
        };
        if arch == "src" {
            continue;
        }
        let filename = format!("{name}-{version}-{release}.{arch}.rpm");
        container.arg(format!("/rpms/{filename}"));
        rpms.push(Rpm {
            sha256,
            name,
            epoch: (epoch != "-").then_some(epoch),
            version,
            release,
            arch,
            path: cache.join(&filename),
            filename,
            preinstall: bootstrap_payload(name),
            runscripts: name == "filesystem",
            vminstall: false,
        });
    }
    if let Some(boot) = boot {
        container.arg("/project-boot.rpm");
        rpms.push(Rpm {
            sha256: boot.sha256,
            name: boot.name,
            epoch: None,
            version: "1",
            release: "1",
            arch: ARCH,
            filename: boot.filename.into(),
            path: boot.path.into(),
            preinstall: false,
            runscripts: false,
            vminstall: true,
        });
    }
    REPOSITORY.dependencies(container, rpms)
}

pub(super) fn buildinfo(
    package: &str,
    recipe: &str,
    revision: &str,
    dependencies: &str,
    debuginfo: bool,
) -> String {
    REPOSITORY.buildinfo(package, recipe, revision, dependencies, debuginfo)
}
