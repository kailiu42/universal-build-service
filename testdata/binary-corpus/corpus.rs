//! Shared input for the native corpus acceptance tests.

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

const HEADER: &str = "file\tformat\tdistro\tlicense\tsha256\tname\tepoch\tversion\trelease\tarch\tsource\tpayload\tfeatures";

#[allow(dead_code, reason = "each acceptance target uses different columns")]
pub struct Sample {
    pub path: PathBuf,
    pub format: String,
    pub distro: String,
    pub license: String,
    pub sha256: String,
    pub name: String,
    pub epoch: u64,
    pub version: String,
    pub release: String,
    pub arch: String,
    pub source: String,
    pub payload: String,
    pub features: String,
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn samples() -> io::Result<Vec<Sample>> {
    let root = env::var_os("UBS_BINARY_CORPUS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/binary-corpus"),
        PathBuf::from,
    );
    let root = root.canonicalize()?;
    let manifest = fs::read_to_string(root.join("manifest.tsv"))?;
    let mut lines = manifest.lines();
    if lines.next() != Some(HEADER) {
        return Err(invalid(format!(
            "invalid manifest header in {}",
            root.display()
        )));
    }
    let mut samples = Vec::new();
    let mut checksums = Vec::new();
    for (index, line) in lines.enumerate() {
        let bad_row = || invalid(format!("{}:manifest.tsv:{}", root.display(), index + 2));
        let mut columns = line.split('\t');
        let mut fields = [""; 13];
        for field in &mut fields {
            *field = columns.next().ok_or_else(bad_row)?;
        }
        let [
            file,
            format,
            distro,
            license,
            sha256,
            name,
            epoch,
            version,
            release,
            arch,
            source,
            payload,
            features,
        ] = fields;
        let relative = Path::new(file);
        if columns.next().is_some()
            || file.is_empty()
            || file.contains('\\')
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            || sha256.len() != 64
            || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(bad_row());
        }
        writeln!(checksums, "{sha256}  {file}")?;
        samples.push(Sample {
            path: root.join(relative),
            format: format.into(),
            distro: distro.into(),
            license: license.into(),
            sha256: sha256.into(),
            name: name.into(),
            epoch: epoch.parse().map_err(|_| bad_row())?,
            version: version.into(),
            release: release.into(),
            arch: arch.into(),
            source: source.into(),
            payload: payload.into(),
            features: features.into(),
        });
    }
    if samples.is_empty() {
        return Err(invalid(format!(
            "empty binary corpus in {}",
            root.display()
        )));
    }
    let mut checker = Command::new("sha256sum")
        .args(["--check", "--strict", "--quiet", "-"])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .spawn()?;
    let written = checker
        .stdin
        .take()
        .expect("piped checksum input")
        .write_all(&checksums);
    let status = checker.wait()?;
    written?;
    if !status.success() {
        return Err(invalid(format!(
            "corpus checksum failure in {}",
            root.display()
        )));
    }
    Ok(samples)
}

#[allow(
    dead_code,
    reason = "the signer acceptance test does not use OCI tools"
)]
pub fn image(repository: &str) -> &'static str {
    include_str!("../../.github/corpus-images.txt")
        .lines()
        .map(str::trim)
        .find(|line| {
            line.split_once(':')
                .is_some_and(|(name, _)| name == repository)
        })
        .unwrap_or_else(|| panic!("missing pinned corpus tool image for {repository}"))
}
