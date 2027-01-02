// SPDX-License-Identifier: Apache-2.0

use std::{fmt::Write as _, fs, path::Path};

use anyhow::{Context, Result, ensure};
use ubs_proto::worker::v1::BinaryInput;

use super::storage::LockedBinary;
use crate::fixture::{ARCH, IMAGE, LOCK, docker, mount_readonly};

const PROJECT: &str = "openSUSE:Leap:16.0";
const REPOSITORY: &str = "standard";

pub(super) struct BootRpm<'a> {
    pub(super) path: &'a Path,
    pub(super) sha256: &'a str,
    pub(super) name: &'a str,
    pub(super) filename: &'a str,
}

struct Rpm<'a> {
    sha256: &'a str,
    name: &'a str,
    epoch: &'a str,
    version: &'a str,
    release: &'a str,
    arch: &'a str,
    filename: String,
    boot_path: Option<&'a Path>,
}

pub(super) fn locked_rpms(boot: Option<BootRpm<'_>>) -> Result<(Vec<LockedBinary>, String)> {
    let cache = fs::canonicalize(
        std::env::var_os("UBS_LEAP_PATCH_FIXTURE").context("set UBS_LEAP_PATCH_FIXTURE")?,
    )?;
    let mut container = docker();
    mount_readonly(&mut container, &cache, "/rpms")?;
    if let Some(boot) = &boot {
        mount_readonly(&mut container, boot.path, "/project-boot.rpm")?;
    }
    container.args([
        "--entrypoint",
        "/usr/bin/rpm",
        IMAGE,
        "-qp",
        "--nodigest",
        "--nosignature",
        "--qf",
        "%|SIGMD5?{%{SIGMD5}}:{%{SHA256HEADER}}|\n",
    ]);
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
            epoch,
            version,
            release,
            arch,
            filename,
            boot_path: None,
        });
    }
    if let Some(boot) = &boot {
        container.arg("/project-boot.rpm");
        rpms.push(Rpm {
            sha256: boot.sha256,
            name: boot.name,
            epoch: "-",
            version: "1",
            release: "1",
            arch: ARCH,
            filename: boot.filename.into(),
            boot_path: Some(boot.path),
        });
    }
    // The whole-file SHA-256 pins come from the lock and test input; RPM supplies
    // just the separate OBS header identifiers needed in buildinfo.
    let headers = container
        .output()
        .context("query locked Leap RPM headers")?;
    ensure!(
        headers.status.success(),
        "could not query locked Leap RPM headers: {}",
        String::from_utf8_lossy(&headers.stderr)
    );
    let headers = std::str::from_utf8(&headers.stdout)?;
    ensure!(
        headers.lines().count() == rpms.len(),
        "RPM header count differs from lock"
    );

    let mut dependencies = String::new();
    let mut binaries = Vec::with_capacity(rpms.len());
    for (rpm, header) in rpms.into_iter().zip(headers.lines()) {
        let Rpm {
            sha256,
            name,
            epoch,
            version,
            release,
            arch,
            filename,
            boot_path,
        } = rpm;
        ensure!(
            matches!(header.len(), 32 | 64) && header.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid OBS header identifier for {filename}"
        );
        let hdrmd5 = header[..32].to_ascii_lowercase();
        let path = boot_path.map_or_else(|| cache.join(&filename), Path::to_path_buf);
        let size = path.metadata()?.len();
        let mut digest = [0; 32];
        hex::decode_to_slice(sha256, &mut digest)?;
        write!(
            &mut dependencies,
            r#"  <bdep name="{name}" version="{version}" release="{release}" arch="{arch}" project="{PROJECT}" repository="{REPOSITORY}" repoarch="{ARCH}" package="{name}" binary="{filename}" hdrmd5="{hdrmd5}""#
        )?;
        if epoch != "-" {
            write!(&mut dependencies, r#" epoch="{epoch}""#)?;
        }
        if boot_path.is_some() {
            dependencies.push_str(r#" vminstall="1""#);
        }
        if name == "filesystem" {
            dependencies.push_str(r#" preinstall="1" runscripts="1""#);
        }
        dependencies.push_str("/>\n");
        binaries.push(LockedBinary {
            record: BinaryInput {
                project: PROJECT.into(),
                repository: REPOSITORY.into(),
                arch: ARCH.into(),
                package: name.into(),
                name: name.into(),
                filename,
                hdrmd5,
                sha256: sha256.into(),
                size,
                url: String::new(),
            },
            path,
            sha256: digest,
        });
    }
    Ok((binaries, dependencies))
}

pub(super) fn buildinfo(
    package: &str,
    recipe: &str,
    revision: &str,
    dependencies: &str,
    debuginfo: bool,
) -> String {
    format!(
        r#"<buildinfo project="{PROJECT}" package="{package}" repository="{REPOSITORY}">
  <arch>{ARCH}</arch>
  <srcmd5>{revision}</srcmd5>
  <verifymd5>{revision}</verifymd5>
  <file>{recipe}</file>
  <config>Type: spec</config>{debug}
{dependencies}</buildinfo>"#,
        debug = if debuginfo {
            "\n  <debuginfo>1</debuginfo>"
        } else {
            ""
        },
    )
}
