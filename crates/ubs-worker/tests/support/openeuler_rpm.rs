// SPDX-License-Identifier: Apache-2.0

use std::{env, fs, path::Path, process::Command};

use anyhow::{Context as _, Result, ensure};
use axum::body::Bytes;

use super::{
    hex_sha256,
    rpm::{Repository, Rpm, header_query},
    source_revision,
    storage::ReplayInputs,
};

const LOCK: &str = include_str!("../../../ubs-builder/tests/fixtures/openeuler_zlib/rpms.lock");
const REPOSITORY: Repository = Repository {
    project: "openEuler:24.03:LTS:SP5",
    name: "everything",
};

// UBS-834's openEuler SP5 project config has no Runscripts directive.
const PREINSTALL: &[&str] = &[
    "filesystem",
    "setup",
    "glibc",
    "glibc-common",
    "bash",
    "coreutils",
    "rpm",
    "rpm-libs",
    "attr",
    "bzip2",
    "elfutils-libelf",
    "elfutils-libs",
    "file-libs",
    "ima-evm-utils-libs",
    "libacl",
    "libarchive",
    "libcap",
    "libgomp",
    "libselinux",
    "libxml2",
    "lua",
    "lz4",
    "ncurses-libs",
    "openssl-libs",
    "pcre2",
    "popt",
    "readline",
    "xz-libs",
    "zlib",
    "zstd",
    // The runtime unpacks only flagged payloads. Include coreutils' libgmp
    // and libimaevm's TSS libraries so the bootstrap tools can load.
    "gmp",
    "tpm2-tss",
];

pub(super) fn build_inputs() -> Result<(ReplayInputs, String)> {
    let cache = fs::canonicalize(
        env::var_os("UBS_OPENEULER_ZLIB_FIXTURE").context("set UBS_OPENEULER_ZLIB_FIXTURE")?,
    )?;
    let mut query = Command::new("rpm");
    header_query(&mut query);
    let mut rpms = Vec::new();
    let mut source = None;
    for line in LOCK.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut columns = line.split_ascii_whitespace();
        let [Some(nevra), Some(path), Some(sha256), None] = std::array::from_fn(|_| columns.next())
        else {
            anyhow::bail!("malformed openEuler RPM lock row: {line}");
        };
        let filename = Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .with_context(|| format!("missing filename in openEuler RPM lock: {line}"))?;
        let rpm = locked_rpm(nevra, sha256, filename, &cache)
            .with_context(|| format!("malformed openEuler NEVRA in lock: {line}"))?;
        if rpm.arch == "src" {
            ensure!(
                rpm.name == "zlib" && source.replace(rpm).is_none(),
                "expected one zlib source RPM in the lock"
            );
        } else {
            query.arg(&rpm.path);
            rpms.push(rpm);
        }
    }
    for name in PREINSTALL {
        ensure!(
            rpms.iter().any(|rpm| &rpm.name == name),
            "openEuler lock lacks Preinstall package {name}"
        );
    }
    let source = source.context("openEuler lock lacks the zlib source RPM")?;
    let source_digest = hex_sha256(
        &fs::read(&source.path).with_context(|| format!("read {}", source.path.display()))?,
    );
    ensure!(
        source_digest == source.sha256,
        "bad digest for {}",
        source.filename
    );
    let extracted = tempfile::tempdir()?;
    crate::fixture::extract_srpm(&source.path, extracted.path())?;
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
            .map_err(|name| anyhow::anyhow!("non-UTF-8 zlib SRPM member: {name:?}"))?;
        sources.push((name, Bytes::from(fs::read(entry.path())?)));
    }
    let views: Vec<_> = sources
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_ref()))
        .collect();
    let revision = source_revision(&views);
    let (binaries, dependencies) = REPOSITORY.dependencies(query, rpms)?;
    let buildinfo = REPOSITORY.buildinfo("zlib", "zlib.spec", &revision, &dependencies, false);
    Ok((ReplayInputs { sources, binaries }, buildinfo))
}

fn locked_rpm<'a>(
    nevra: &'a str,
    sha256: &'a str,
    filename: &str,
    cache: &Path,
) -> Option<Rpm<'a>> {
    let (nvr, arch) = nevra.rsplit_once('.')?;
    let (nv, release) = nvr.rsplit_once('-')?;
    let (name, ev) = nv.rsplit_once('-')?;
    let (epoch, version) = ev
        .split_once(':')
        .map_or((None, ev), |(epoch, version)| (Some(epoch), version));
    Some(Rpm {
        sha256,
        name,
        epoch,
        version,
        release,
        arch,
        filename: filename.into(),
        path: cache.join(filename),
        preinstall: PREINSTALL.contains(&name),
        runscripts: false,
        vminstall: false,
    })
}
