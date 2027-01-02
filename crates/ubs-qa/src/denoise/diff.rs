// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::checksum::lowercase_hex;

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Ord, PartialOrd, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub(super) enum Format {
    Rpm,
    Deb,
    Arch,
    Apk,
}

impl Format {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Rpm => "rpm",
            Self::Deb => "deb",
            Self::Arch => "arch",
            Self::Apk => "apk",
        }
    }
}

pub(super) struct Pair<'a> {
    pub left: &'a Path,
    pub right: &'a Path,
    pub format: Format,
    pub profile: &'a str,
    pub arch: &'a str,
    pub stage: &'a str,
    pub entries: Option<u64>,
    pub expanded_bytes: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    schema: String,
    #[serde(deserialize_with = "nullable")]
    format: Option<Format>,
    #[serde(deserialize_with = "nullable")]
    profile: Option<String>,
    pub class: String,
    pub reason: String,
    #[serde(deserialize_with = "nullable")]
    left: Option<Digests>,
    #[serde(deserialize_with = "nullable")]
    right: Option<Digests>,
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Digests {
    original: String,
    container: String,
    metadata: String,
    tree: String,
}

fn hex_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Report {
    fn validate(&self, pair: &Pair<'_>) -> Result<()> {
        ensure!(
            self.schema == "ubs.package.diff/v1",
            "unrecognized diagnostic schema"
        );
        let allowed = match self.class.as_str() {
            "Exact" => &["exact"][..],
            "ContainerOnly" => &["gzip_mtime"],
            "Changed" => &[
                "set_changed",
                "identity_changed",
                "signature_changed",
                "side_file_changed",
                "tree_changed",
                "metadata_changed",
                "container_changed",
            ],
            "Unknown" => &[
                "invalid_manifest",
                "incomparable",
                "inventory_mismatch",
                "invalid_identity",
                "duplicate_key",
                "binding_mismatch",
                "input_drift",
                "unsupported",
                "malformed",
                "truncated",
                "trailing_data",
                "limit_bytes",
                "limit_entries",
                "limit_path",
                "isolation",
                "timeout",
                "cancelled",
                "worker_failed",
            ],
            _ => &[],
        };
        ensure!(
            allowed.contains(&self.reason.as_str()),
            "invalid diagnostic class/reason: {}/{}",
            self.class,
            self.reason
        );
        ensure!(
            !matches!(self.reason.as_str(), "isolation" | "worker_failed"),
            "diagnostic environment failed: {} (requires non-root Linux and only stdio inherited)",
            self.reason
        );
        if self.class == "Unknown" {
            ensure!(
                self.format.is_none()
                    && self.profile.is_none()
                    && self.left.is_none()
                    && self.right.is_none(),
                "Unknown unexpectedly contains partial evidence"
            );
            return Ok(());
        }
        let (Some(left), Some(right)) = (&self.left, &self.right) else {
            anyhow::bail!("diagnostic omitted comparison digests");
        };
        let expected_profile = lowercase_hex(&Sha256::digest(pair.profile.as_bytes()));
        ensure!(
            self.format == Some(pair.format)
                && self.profile.as_deref() == Some(expected_profile.as_str()),
            "diagnostic evidence is for the wrong format or profile"
        );
        for side in [left, right] {
            ensure!(
                [&side.original, &side.container, &side.metadata, &side.tree]
                    .into_iter()
                    .all(|value| hex_digest(value)),
                "diagnostic emitted invalid digests"
            );
        }
        match self.class.as_str() {
            "Exact" => ensure!(left == right, "Exact digests disagree"),
            "ContainerOnly" => ensure!(
                left.original != right.original
                    && left.container == right.container
                    && left.metadata == right.metadata
                    && left.tree == right.tree,
                "ContainerOnly must differ only in original digests"
            ),
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Fingerprint {
    pub size: u64,
    pub sha256: String,
    device: u64,
    inode: u64,
    mtime: (i64, i64),
}

fn stamp(metadata: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        metadata.len(),
        metadata.dev(),
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    )
}

fn fingerprint(path: &Path) -> Result<Fingerprint> {
    let before = fs::symlink_metadata(path)?;
    ensure!(
        before.is_file(),
        "not a regular artifact: {}",
        path.display()
    );
    let mut file = File::open(path)?;
    ensure!(
        stamp(&before) == stamp(&file.metadata()?),
        "artifact replaced: {}",
        path.display()
    );
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 8192];
    loop {
        let len = file.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        digest.update(&buffer[..len]);
        size += len as u64;
    }
    ensure!(
        size == before.len() && stamp(&before) == stamp(&fs::symlink_metadata(path)?),
        "artifact drift while reading: {}",
        path.display()
    );
    Ok(Fingerprint {
        size,
        sha256: lowercase_hex(&digest.finalize()),
        device: before.dev(),
        inode: before.ino(),
        mtime: (before.mtime(), before.mtime_nsec()),
    })
}

pub(super) type Inventory = BTreeMap<String, Fingerprint>;

pub(super) fn inventory(root: &Path) -> Result<Inventory> {
    fs::read_dir(root)
        .with_context(|| format!("read artifact inventory {}", root.display()))?
        .map(|entry| {
            let entry = entry?;
            let name = lowercase_hex(entry.file_name().as_encoded_bytes());
            let artifact = fingerprint(&entry.path())
                .with_context(|| format!("fingerprint {}", entry.path().display()))?;
            Ok((name, artifact))
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    MainPackage,
    Package,
    SourcePackage,
    Signature,
    Auxiliary,
}

fn role(format: Format, name: &[u8]) -> Role {
    if name.ends_with(b".sig") || name.ends_with(b".asc") {
        return Role::Signature;
    }
    match format {
        Format::Rpm if name.ends_with(b".src.rpm") || name.ends_with(b".nosrc.rpm") => {
            Role::SourcePackage
        }
        Format::Deb if name.ends_with(b".dsc") => Role::SourcePackage,
        Format::Rpm if name.ends_with(b".rpm") => Role::Package,
        Format::Deb
            if name.ends_with(b".deb") || name.ends_with(b".udeb") || name.ends_with(b".ddeb") =>
        {
            Role::Package
        }
        Format::Arch => arch_role(name),
        Format::Apk if name.ends_with(b".apk") => Role::Package,
        _ => Role::Auxiliary,
    }
}

fn arch_role(name: &[u8]) -> Role {
    let stem = [
        b".gz".as_slice(),
        b".xz",
        b".zst",
        b".bz2",
        b".lrz",
        b".lzo",
        b".Z",
        b".lz4",
        b".lz",
    ]
    .into_iter()
    .find_map(|extension| name.strip_suffix(extension))
    .unwrap_or(name);
    if stem.ends_with(b".pkg.tar") {
        Role::Package
    } else if stem.ends_with(b".src.tar") {
        Role::SourcePackage
    } else {
        Role::Auxiliary
    }
}

#[derive(Serialize)]
struct Entry<'a> {
    name_hex: &'a str,
    role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_hex: Option<&'a str>,
    size: u64,
    sha256: &'a str,
}

fn entries(format: Format, files: &Inventory) -> Result<Vec<Entry<'_>>> {
    let named = files
        .iter()
        .map(|(hex, file)| {
            let name: Vec<u8> = hex
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    let nibble = |b| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
                    nibble(pair[0]) * 16 + nibble(pair[1])
                })
                .collect();
            (role(format, &name), name, hex.as_str(), file)
        })
        .collect::<Vec<_>>();
    let packages = named.iter().filter(|n| n.0 == Role::Package);
    let main_package = packages
        .clone()
        .min_by_key(|n| {
            // Prefer a non-debug output. RPM supports collections with no main package.
            let debug = [
                b"-debug".as_slice(),
                b"-dbgsym",
                b"-debuginfo",
                b"-debugsource",
            ]
            .into_iter()
            .any(|marker| n.1.windows(marker.len()).any(|piece| piece == marker));
            (debug, n.2)
        })
        .map(|n| n.2);
    named
        .iter()
        .map(|(base_role, name, hex, file)| {
            let format_declaration = format == Format::Deb
                && (name.ends_with(b".changes") || name.ends_with(b".buildinfo"));
            let native_source_tar = format == Format::Deb
                && *base_role == Role::Auxiliary
                && [b".tar.".as_slice(), b".diff."]
                    .into_iter()
                    .any(|marker| name.windows(marker.len()).any(|piece| piece == marker));
            let owner_hex = if *base_role == Role::Signature {
                let owner = name
                    .strip_suffix(b".sig")
                    .or_else(|| name.strip_suffix(b".asc"))
                    .context("signature without target suffix")?;
                named.iter().find(|n| n.1 == owner).map(|n| n.2)
            } else if native_source_tar {
                // Debian declarations carry exact hashes and verify the binding. Match
                // the source name here rather than handing it to a binary package.
                let source = name.split(|b| *b == b'_').next().unwrap_or(name);
                unique_owner(
                    named
                        .iter()
                        .filter(|n| {
                            n.1.ends_with(b".dsc")
                                && n.1
                                    .strip_prefix(source)
                                    .is_some_and(|s| s.starts_with(b"_"))
                        })
                        .map(|n| n.2),
                )
            } else if *base_role == Role::Auxiliary && !format_declaration {
                unique_owner(
                    named
                        .iter()
                        .filter(|n| {
                            matches!(n.0, Role::Package | Role::SourcePackage)
                                && name
                                    .strip_prefix(n.1.as_slice())
                                    .is_some_and(|rest| rest.starts_with(b"."))
                        })
                        .map(|n| n.2),
                )
                .or_else(|| unique_owner(packages.clone().map(|n| n.2)))
            } else {
                None
            };
            ensure!(
                owner_hex.is_some()
                    || !(*base_role == Role::Signature
                        || native_source_tar
                        || (*base_role == Role::Auxiliary && !format_declaration)),
                "no unambiguous native owner for {}",
                String::from_utf8_lossy(name)
            );
            Ok(Entry {
                name_hex: hex,
                role: if native_source_tar {
                    Role::SourcePackage
                } else if format != Format::Rpm && Some(*hex) == main_package {
                    Role::MainPackage
                } else {
                    *base_role
                },
                owner_hex,
                size: file.size,
                sha256: &file.sha256,
            })
        })
        .collect()
}

fn unique_owner<'a>(mut owners: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let first = owners.next()?;
    owners.next().is_none().then_some(first)
}

fn manifest(pair: &Pair<'_>, root: &Path, files: &Inventory, path: &Path) -> Result<()> {
    let body = serde_json::json!({
        "schema": "ubs.package.diff.input/v1",
        "format": pair.format.name(),
        "stage": pair.stage,
        "profile": pair.profile,
        "arch": pair.arch,
        "root": root.canonicalize()?,
        "limits": {"entries": pair.entries, "expanded_bytes": pair.expanded_bytes},
        "files": entries(pair.format, files)?,
    });
    serde_json::to_writer(File::create(path)?, &body)?;
    Ok(())
}

pub(super) fn compare(bin: &Path, pair: Pair<'_>) -> Result<Report> {
    compare_checked(bin, pair, |_, _| Ok(()))
}

pub(super) fn compare_checked(
    bin: &Path,
    pair: Pair<'_>,
    verify: impl FnOnce(&Inventory, &Inventory) -> Result<()>,
) -> Result<Report> {
    let before = [inventory(pair.left)?, inventory(pair.right)?];
    verify(&before[0], &before[1])?;
    let work = tempfile::tempdir()?;
    let left = work.path().join("left.json");
    let right = work.path().join("right.json");
    manifest(&pair, pair.left, &before[0], &left)?;
    manifest(&pair, pair.right, &before[1], &right)?;
    let output = Command::new(bin)
        .arg("--left")
        .arg(&left)
        .arg("--right")
        .arg(&right)
        .stdin(Stdio::null())
        .output();
    ensure!(
        before == [inventory(pair.left)?, inventory(pair.right)?],
        "diagnostic artifacts changed during comparison"
    );
    let output = output.with_context(|| format!("start diagnostic {}", bin.display()))?;
    ensure!(
        output.status.success(),
        "diagnostic exited {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let line = output
        .stdout
        .strip_suffix(b"\n")
        .context("diagnostic output is not a JSON line")?;
    ensure!(
        !line.contains(&b'\n'),
        "diagnostic output contains multiple lines"
    );
    let report: Report = serde_json::from_slice(line).context("decode diagnostic JSON")?;
    report.validate(&pair)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_non_utf8_names_and_binds_attached_outputs() -> Result<()> {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;

        let dir = tempfile::tempdir()?;
        for name in [
            b"x\xff.pkg.tar.zst".as_slice(),
            b"x\xff.pkg.tar.zst.sig",
            b"x\xff.pkg.tar.zst.info",
        ] {
            fs::write(dir.path().join(OsStr::from_bytes(name)), "bytes")?;
        }
        let files = inventory(dir.path())?;
        let rows = entries(Format::Arch, &files)?;
        let rows = serde_json::to_value(rows)?;
        let main = "78ff2e706b672e7461722e7a7374";
        assert_eq!(rows[0]["name_hex"], main);
        assert_eq!(rows[0]["role"], "main_package");
        assert_eq!(rows[1]["role"], "auxiliary");
        assert_eq!(rows[1]["owner_hex"], main);
        assert_eq!(rows[2]["role"], "signature");
        assert_eq!(rows[2]["owner_hex"], main);
        Ok(())
    }

    #[test]
    fn detects_replacement_even_when_bytes_and_mtime_match() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("x.deb");
        fs::write(&path, b"bytes")?;
        let before = inventory(dir.path())?;
        let replacement = dir.path().join("replacement");
        fs::copy(&path, &replacement)?;
        File::open(&replacement)?.set_modified(path.metadata()?.modified()?)?;
        fs::rename(&replacement, &path)?;
        let after = inventory(dir.path())?;
        assert_eq!(before["782e646562"].sha256, after["782e646562"].sha256);
        assert_eq!(before["782e646562"].mtime, after["782e646562"].mtime);
        assert_ne!(before, after);
        Ok(())
    }

    #[test]
    fn binds_native_debian_source_tar_to_its_declaration() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for name in ["aaa_1_all.deb", "source_1.dsc", "source_1.tar.xz"] {
            fs::write(dir.path().join(name), "bytes")?;
        }
        let files = inventory(dir.path())?;
        let rows = serde_json::to_value(entries(Format::Deb, &files)?)?;
        assert_eq!(rows[2]["role"], "source_package");
        assert_eq!(rows[2]["owner_hex"], lowercase_hex(b"source_1.dsc"));
        Ok(())
    }

    #[test]
    fn rejects_missing_nullable_field_and_reuse_state() -> Result<()> {
        let raw = r#"{"schema":"ubs.package.diff/v1","format":null,"profile":null,
            "class":"Unchanged","reason":"exact","left":null,"right":null}"#;
        assert!(serde_json::from_str::<Report>(&raw.replace(r#","right":null"#, "")).is_err());
        let report: Report = serde_json::from_str(raw)?;
        let pair = Pair {
            left: Path::new("left"),
            right: Path::new("right"),
            format: Format::Rpm,
            profile: "qa",
            arch: "x86_64",
            stage: "build",
            entries: None,
            expanded_bytes: None,
        };
        assert!(report.validate(&pair).is_err());
        Ok(())
    }
}
