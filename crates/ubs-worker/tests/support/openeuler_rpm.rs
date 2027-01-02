// SPDX-License-Identifier: Apache-2.0

use std::{env, fs, path::Path, process::Command};

use anyhow::{Context as _, Result, ensure};

use super::{
    rpm::{Repository, Rpm, header_query, replay_srpm},
    storage::ReplayInputs,
};

const LOCK: &str = include_str!("../../../ubs-builder/tests/fixtures/openeuler_zlib/rpms.lock");
const REPOSITORY: Repository = Repository {
    project: "openEuler:24.03:LTS:SP5",
    name: "everything",
};
const SP4_REPOSITORY: Repository = Repository {
    project: "openEuler:24.03:LTS:SP4",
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
    let mut rpms = Vec::new();
    let mut sp4_rpms = Vec::new();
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
        } else if path.starts_with("openEuler-24.03-LTS-SP4/") {
            sp4_rpms.push(rpm);
        } else {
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
    let locked_dependencies = |repository: &Repository, rpms: Vec<Rpm<'_>>| {
        let mut query = Command::new("rpm");
        header_query(&mut query);
        query.args(rpms.iter().map(|rpm| &rpm.path));
        repository.dependencies(query, rpms)
    };
    let (mut binaries, mut dependencies) = locked_dependencies(&REPOSITORY, rpms)?;
    let (sp4_binaries, sp4_dependencies) = locked_dependencies(&SP4_REPOSITORY, sp4_rpms)?;
    binaries.extend(sp4_binaries);
    dependencies.push_str(&sp4_dependencies);
    let (inputs, revision) = replay_srpm(&source.path, source.sha256, binaries)?;
    let buildinfo = REPOSITORY.buildinfo("zlib", "zlib.spec", &revision, &dependencies, false);
    Ok((inputs, buildinfo))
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
