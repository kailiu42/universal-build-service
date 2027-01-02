// SPDX-License-Identifier: Apache-2.0

use std::{
    fmt::Write as _,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, ensure};
use axum::body::Bytes;
use sha2::{Digest as _, Sha256};
use ubs_proto::worker::v1::BinaryInput;

use super::{
    source_revision,
    storage::{LockedBinary, ReplayInputs},
};
use crate::fixture::{ARCH, extract_srpm};

pub(super) struct Repository {
    pub(super) project: &'static str,
    pub(super) name: &'static str,
}

pub(super) struct Rpm<'a> {
    pub(super) sha256: &'a str,
    pub(super) name: &'a str,
    pub(super) epoch: Option<&'a str>,
    pub(super) version: &'a str,
    pub(super) release: &'a str,
    pub(super) arch: &'a str,
    pub(super) filename: String,
    pub(super) path: PathBuf,
    pub(super) preinstall: bool,
    pub(super) runscripts: bool,
    pub(super) vminstall: bool,
}

pub(super) fn header_query(command: &mut Command) {
    command.args([
        "-qp",
        "--nodigest",
        "--nosignature",
        "--qf",
        "%{EPOCHNUM}\t%|SIGMD5?{%{SIGMD5}}:{%{SHA256HEADER}}|\n",
        "--",
    ]);
}

pub(super) fn replay_srpm(
    path: &Path,
    sha256: &str,
    binaries: Vec<LockedBinary>,
) -> Result<(ReplayInputs, String)> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let len = file.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        digest.update(&buffer[..len]);
    }
    ensure!(
        hex::encode(digest.finalize()) == sha256,
        "bad digest for {}",
        path.display()
    );

    let extracted = tempfile::tempdir()?;
    extract_srpm(path, extracted.path()).with_context(|| format!("extract {}", path.display()))?;
    let mut sources = Vec::new();
    for entry in fs::read_dir(extracted.path())? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_file(),
            "unexpected SRPM member: {:?}",
            entry.path()
        );
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| anyhow::anyhow!("non-UTF-8 SRPM member: {name:?}"))?;
        sources.push((name, Bytes::from(fs::read(entry.path())?)));
    }
    let views: Vec<_> = sources
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_ref()))
        .collect();
    let revision = source_revision(&views);
    Ok((ReplayInputs { sources, binaries }, revision))
}

impl Repository {
    pub(super) fn dependencies(
        &self,
        mut query: Command,
        rpms: Vec<Rpm<'_>>,
    ) -> Result<(Vec<LockedBinary>, String)> {
        let Self {
            project,
            name: repository,
        } = self;
        // Whole-file SHA-256 pins come from the lock. RPM supplies the separate
        // OBS header identifiers needed in buildinfo.
        let headers = query
            .output()
            .with_context(|| format!("query locked RPM headers for {project}"))?;
        ensure!(
            headers.status.success(),
            "could not query locked RPM headers for {project}: {}",
            String::from_utf8_lossy(&headers.stderr)
        );
        let headers = std::str::from_utf8(&headers.stdout)?;
        ensure!(
            headers.lines().count() == rpms.len(),
            "{project} RPM header count differs from lock"
        );

        let mut dependencies = String::new();
        let mut binaries = Vec::with_capacity(rpms.len());
        for (rpm, line) in rpms.into_iter().zip(headers.lines()) {
            let Rpm {
                sha256,
                name,
                epoch,
                version,
                release,
                arch,
                filename,
                path,
                preinstall,
                runscripts,
                vminstall,
            } = rpm;
            // Some repository locks omit epochs from their NEVRA labels.
            let (actual_epoch, header) = line
                .split_once('\t')
                .with_context(|| format!("missing RPM header fields for {filename}"))?;
            let actual_epoch = actual_epoch
                .parse::<u32>()
                .with_context(|| format!("invalid RPM epoch for {filename}"))?;
            if let Some(epoch) = epoch {
                ensure!(
                    epoch.parse::<u32>()? == actual_epoch,
                    "RPM epoch differs from the lock for {filename}"
                );
            }
            ensure!(
                matches!(header.len(), 32 | 64)
                    && header.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid OBS header identifier for {filename}"
            );
            let hdrmd5 = header[..32].to_ascii_lowercase();
            let size = path.metadata()?.len();
            let mut digest = [0; 32];
            hex::decode_to_slice(sha256, &mut digest)?;
            write!(
                dependencies,
                r#"  <bdep name="{name}" version="{version}" release="{release}" arch="{arch}" project="{project}" repository="{repository}" repoarch="{ARCH}" package="{name}" binary="{filename}" hdrmd5="{hdrmd5}""#
            )?;
            if actual_epoch != 0 {
                write!(dependencies, r#" epoch="{actual_epoch}""#)?;
            }
            for (flag, enabled) in [
                ("vminstall", vminstall),
                ("preinstall", preinstall),
                ("runscripts", runscripts),
            ] {
                if enabled {
                    write!(dependencies, r#" {flag}="1""#)?;
                }
            }
            dependencies.push_str("/>\n");
            binaries.push(LockedBinary {
                record: BinaryInput {
                    project: (*project).into(),
                    repository: (*repository).into(),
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
        &self,
        package: &str,
        recipe: &str,
        revision: &str,
        dependencies: &str,
        debuginfo: bool,
    ) -> String {
        let Self {
            project,
            name: repository,
        } = self;
        let debug = if debuginfo {
            "\n  <debuginfo>1</debuginfo>"
        } else {
            ""
        };
        format!(
            r#"<buildinfo project="{project}" package="{package}" repository="{repository}">
  <arch>{ARCH}</arch>
  <srcmd5>{revision}</srcmd5>
  <verifymd5>{revision}</verifymd5>
  <file>{recipe}</file>
  <config>Type: spec</config>{debug}
{dependencies}</buildinfo>"#,
        )
    }
}
