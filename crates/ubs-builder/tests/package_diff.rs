// SPDX-License-Identifier: Apache-2.0

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::{Compression, GzBuilder};
use md5::Md5;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[path = "package_diff/corpus.rs"]
mod corpus_tests;
#[path = "package_diff/rpm.rs"]
mod rpm_fixture;

const PAYLOAD: &str = "private payload marker: original";
const OTHER_PAYLOAD: &str = "private payload marker: modified";
const PRIVATE_DIR: &str = "private-package-diff-fixture";
const MAIN_NAME: &str = "fixture";

fn diagnostic_command() -> Command {
    // Cargo forwards the runner's inheritable descriptors to test executables.
    // Start the CLI with just stdio, as required by its isolation contract.
    // The shell is test-only; arguments never enter the script. Only numeric
    // descriptors from the shell's own procfs inventory enter a redirection.
    let mut command = Command::new("/bin/bash");
    command.env_clear().args([
        "-c",
        r#"
for descriptor in /proc/$$/fd/*; do
    fd=${descriptor##*/}
    case "$fd" in 0|1|2|''|*[!0-9]*) continue ;; esac
    eval "exec $fd>&-" || exit 1
done
exec "$@"
"#,
        "package-diff-fixture",
        env!("CARGO_BIN_EXE_ubs-package-diff"),
    ]);
    command
}

#[derive(Clone, Copy)]
enum Format {
    Rpm,
    Deb,
    Arch,
    Apk,
}

impl Format {
    fn as_str(self) -> &'static str {
        match self {
            Self::Rpm => "rpm",
            Self::Deb => "deb",
            Self::Arch => "arch",
            Self::Apk => "apk",
        }
    }

    fn arch(self) -> &'static str {
        match self {
            Self::Deb => "amd64",
            _ => "x86_64",
        }
    }

    fn artifact(self, name: &str) -> String {
        match self {
            Self::Rpm => format!("{name}-1-1.x86_64.rpm"),
            Self::Deb => format!("{name}_1-1_amd64.deb"),
            Self::Arch => format!("{name}-1-1-x86_64.pkg.tar.gz"),
            Self::Apk => format!("{name}-1-r0.apk"),
        }
    }

    fn package(self, name: &str, input: Fixture<'_>) -> Vec<u8> {
        match self {
            Self::Rpm => rpm_fixture::package(name, input),
            Self::Deb => {
                let (control, data) = deb_sections(name, input);
                deb(&gzip(&control, input.mtime), &gzip(&data, 0))
            }
            Self::Arch => gzip(&arch_tar(name, input), input.mtime),
            Self::Apk => {
                let data = apk_data(input, 0);
                apk(name, input, &data)
            }
        }
    }

    fn main(self, bytes: &[u8]) -> Artifact<'_> {
        Artifact {
            role: "main_package",
            name: self.artifact(MAIN_NAME),
            bytes,
            owner: None,
        }
    }
}

#[derive(Clone, Copy)]
struct Fixture<'a> {
    description: &'a str,
    content: &'a str,
    mtime: u32,
    mode: u32,
    link: Option<&'a str>,
    script: Option<&'a str>,
}

const BASE: Fixture<'static> = Fixture {
    description: "Fixture package",
    content: PAYLOAD,
    mtime: 0,
    mode: 0o644,
    link: None,
    script: None,
};

fn gzip(bytes: &[u8], mtime: u32) -> Vec<u8> {
    let mut writer = GzBuilder::new()
        .mtime(mtime)
        .write(Vec::new(), Compression::default());
    writer.write_all(bytes).expect("compress fixture");
    writer.finish().expect("finish fixture gzip member")
}

fn tar_archive(write: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    write(&mut tar);
    tar.into_inner().expect("finish fixture tar")
}

fn regular(tar: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8], mode: u32) {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(mode);
    header.set_size(data.len() as u64);
    tar.append_data(&mut header, path, data)
        .expect("write fixture tar file");
}

fn payload(tar: &mut tar::Builder<Vec<u8>>, input: Fixture<'_>) {
    regular(tar, "usr/bin/fixture", input.content.as_bytes(), input.mode);
    if let Some(target) = input.link {
        link(
            tar,
            "usr/bin/fixture-link",
            target,
            tar::EntryType::Symlink,
            0o777,
        );
    }
}

fn link(
    tar: &mut tar::Builder<Vec<u8>>,
    path: &str,
    target: &str,
    kind: tar::EntryType,
    mode: u32,
) {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_size(0);
    tar.append_link(&mut header, path, target)
        .expect("write fixture tar link");
}

fn arch_tar(name: &str, input: Fixture<'_>) -> Vec<u8> {
    tar_archive(|tar| arch_entries(tar, name, input))
}

fn arch_pkginfo(name: &str, input: Fixture<'_>) -> String {
    format!(
        "pkgname = {name}\npkgver = 1-1\narch = x86_64\npkgdesc = {}\n",
        input.description
    )
}

fn arch_entries(tar: &mut tar::Builder<Vec<u8>>, name: &str, input: Fixture<'_>) {
    regular(tar, ".PKGINFO", arch_pkginfo(name, input).as_bytes(), 0o644);
    if let Some(script) = input.script {
        regular(tar, ".INSTALL", script.as_bytes(), 0o644);
    }
    payload(tar, input);
}

fn mtree_file(mtree: &mut String, path: &str, data: &[u8], mode: u32) {
    write!(mtree, "./{path}").expect("write mtree path");
    if mode != 0o644 {
        write!(mtree, " mode={mode:o}").expect("write mtree mode");
    }
    writeln!(
        mtree,
        " time=0 size={} sha256digest={}",
        data.len(),
        hex::encode(Sha256::digest(data))
    )
    .expect("write mtree file declaration");
}

fn arch_mtree(input: Fixture<'_>) -> String {
    let mut mtree = String::from("#mtree\n/set type=file uid=0 gid=0 mode=644\n");
    mtree_file(
        &mut mtree,
        ".PKGINFO",
        arch_pkginfo(MAIN_NAME, input).as_bytes(),
        0o644,
    );
    if let Some(script) = input.script {
        mtree_file(&mut mtree, ".INSTALL", script.as_bytes(), 0o644);
    }
    mtree_file(
        &mut mtree,
        "usr/bin/fixture",
        input.content.as_bytes(),
        input.mode,
    );
    if let Some(target) = input.link {
        writeln!(
            mtree,
            "./usr/bin/fixture-link type=link mode=777 time=0 link={target}"
        )
        .expect("write mtree symlink declaration");
    }
    mtree
}

fn arch_tar_with_mtree(input: Fixture<'_>, mtree: &[u8]) -> Vec<u8> {
    tar_archive(|tar| {
        arch_entries(tar, MAIN_NAME, input);
        regular(tar, ".MTREE", mtree, 0o644);
    })
}

fn deb_sections(name: &str, input: Fixture<'_>) -> (Vec<u8>, Vec<u8>) {
    let metadata = format!(
        "Package: {name}\nVersion: 1-1\nArchitecture: amd64\nMaintainer: Fixture <fixture@example.invalid>\nDescription: {}\n",
        input.description
    );
    let control = tar_archive(|tar| {
        regular(tar, "control", metadata.as_bytes(), 0o644);
        if let Some(script) = input.script {
            regular(tar, "postinst", script.as_bytes(), 0o755);
        }
    });
    (control, tar_archive(|tar| payload(tar, input)))
}

fn deb(control: &[u8], data: &[u8]) -> Vec<u8> {
    let mut ar = b"!<arch>\n".to_vec();
    for (name, bytes) in [
        ("debian-binary", b"2.0\n".as_slice()),
        ("control.tar.gz", control),
        ("data.tar.gz", data),
    ] {
        let name = format!("{name}/");
        writeln!(
            ar,
            "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`",
            0,
            0,
            0,
            "100644",
            bytes.len(),
        )
        .expect("write fixture ar member header");
        ar.extend_from_slice(bytes);
        if bytes.len() % 2 != 0 {
            ar.push(b'\n');
        }
    }
    ar
}

fn apk_data(input: Fixture<'_>, mtime: u32) -> Vec<u8> {
    gzip(&tar_archive(|tar| payload(tar, input)), mtime)
}

fn apk(name: &str, input: Fixture<'_>, data: &[u8]) -> Vec<u8> {
    let metadata = format!(
        "pkgname = {name}\npkgver = 1-r0\narch = x86_64\norigin = {name}\nsize = {}\npkgdesc = {}\ndatahash = {}\n",
        input.content.len(),
        input.description,
        hex::encode(Sha256::digest(data))
    );
    let mut control = tar_archive(|tar| {
        regular(tar, ".PKGINFO", metadata.as_bytes(), 0o644);
        if let Some(script) = input.script {
            regular(tar, ".post-install", script.as_bytes(), 0o755);
        }
    });
    // apk-tools concatenates tar segments, omitting the end records on non-final segments.
    control.truncate(control.len() - 1024);
    let mut package = gzip(&control, input.mtime);
    package.extend_from_slice(data);
    package
}

struct Artifact<'a> {
    role: &'static str,
    name: String,
    bytes: &'a [u8],
    owner: Option<&'a str>,
}

fn manifest(
    area: &Path,
    side: &str,
    format: Format,
    stage: &str,
    arch: &str,
    artifacts: &[Artifact<'_>],
    limits: &Value,
) -> PathBuf {
    let root = format!("{side}-private-artifacts");
    fs::create_dir(area.join(&root)).expect("create fixture artifact directory");
    let files: Vec<_> = artifacts
        .iter()
        .map(|file| {
            fs::write(area.join(&root).join(&file.name), file.bytes).expect("write fixture file");
            let mut entry = json!({
                "role": file.role,
                "name_hex": hex::encode(&file.name),
                "size": file.bytes.len(),
                "sha256": hex::encode(Sha256::digest(file.bytes)),
            });
            if let Some(owner) = file.owner {
                entry["owner_hex"] = json!(hex::encode(owner));
            }
            entry
        })
        .collect();
    let mut input = json!({
        "schema": "ubs.package.diff.input/v1",
        "format": format.as_str(),
        "stage": stage,
        "profile": "fixture-v1",
        "arch": arch,
        "root": root,
        "files": files,
    });
    if !limits.is_null() {
        input["limits"] = limits.clone();
    }
    let path = area.join(format!("{side}.json"));
    fs::write(
        &path,
        serde_json::to_vec(&input).expect("encode fixture manifest"),
    )
    .expect("write fixture manifest");
    path
}

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Directory,
    File(Vec<u8>),
    Symlink(PathBuf),
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u32, Entry)> {
    fn walk(root: &Path, dir: &Path, output: &mut BTreeMap<PathBuf, (u32, Entry)>) {
        for item in fs::read_dir(dir).expect("read fixture directory") {
            let path = item.expect("read fixture directory entry").path();
            let metadata = path.symlink_metadata().expect("stat fixture path");
            let entry = if metadata.is_dir() {
                walk(root, &path, output);
                Entry::Directory
            } else if metadata.is_file() {
                Entry::File(fs::read(&path).expect("read fixture bytes"))
            } else if metadata.is_symlink() {
                Entry::Symlink(fs::read_link(&path).expect("read fixture link"))
            } else {
                panic!("unexpected file type: {}", path.display());
            };
            output.insert(
                path.strip_prefix(root)
                    .expect("fixture path stays within the root")
                    .to_owned(),
                (metadata.permissions().mode(), entry),
            );
        }
    }

    let mut output = BTreeMap::new();
    walk(root, root, &mut output);
    output
}

struct Comparison<'a> {
    format: Format,
    stage: &'static str,
    left: &'a [Artifact<'a>],
    right: &'a [Artifact<'a>],
    limits: Value,
}

impl Comparison<'_> {
    fn expect(self, class: &str, reason: &str) -> Value {
        let arch = self.format.arch();
        self.expect_for_arch(arch, class, reason)
    }

    fn expect_for_arch(self, arch: &str, class: &str, reason: &str) -> Value {
        let tmp = tempfile::Builder::new()
            .prefix(PRIVATE_DIR)
            .tempdir()
            .expect("create fixture root");
        let root = tmp.path();
        let scratch = root.join("scratch");
        fs::create_dir(&scratch).expect("create work directory for the diagnostic");
        let side = |name, artifacts| {
            manifest(
                root,
                name,
                self.format,
                self.stage,
                arch,
                artifacts,
                &self.limits,
            )
        };
        let left = side("left", self.left);
        let right = side("right", self.right);
        let before = snapshot(root);
        let output = diagnostic_command()
            .current_dir(&scratch)
            .env("HOME", &scratch)
            .env("TMPDIR", &scratch)
            .arg("--left")
            .arg(&left)
            .arg("--right")
            .arg(&right)
            .output()
            .expect("run ubs-package-diff");

        assert_eq!(
            snapshot(root),
            before,
            "comparison modified the fixture tree"
        );
        let stdout = String::from_utf8(output.stdout).expect("diagnostic stdout must be UTF-8");
        let stderr = String::from_utf8(output.stderr).expect("diagnostic stderr must be UTF-8");
        for private in [
            PRIVATE_DIR,
            "-private-artifacts",
            "private payload marker",
            "usr/bin/fixture",
        ]
        .into_iter()
        .chain(self.left.iter().chain(self.right).map(|f| f.name.as_str()))
        {
            assert!(
                !stdout.contains(private),
                "stdout leaked {private}: {stdout}"
            );
            assert!(
                !stderr.contains(private),
                "stderr leaked {private}: {stderr}"
            );
        }
        assert!(
            output.status.success(),
            "{}: {stdout}\n{stderr}",
            output.status
        );
        assert!(stderr.is_empty(), "unexpected diagnostic: {stderr}");
        let report: Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
            panic!("comparison did not emit one JSON document: {error}: {stdout}")
        });
        assert_eq!(report["schema"], "ubs.package.diff/v1", "{report}");
        assert_eq!(report["class"], class, "{report}");
        assert_eq!(report["reason"], reason, "{report}");
        for side in ["left", "right"] {
            let value = report
                .get(side)
                .unwrap_or_else(|| panic!("{side}: {report}"));
            assert_eq!(value.is_null(), class == "Unknown", "{report}");
            if class != "Unknown" {
                assert_eq!(report["format"], self.format.as_str(), "{report}");
                for field in ["original", "container", "metadata", "tree"] {
                    let digest = value[field].as_str().unwrap_or_default().as_bytes();
                    assert!(
                        digest.len() == 64
                            && digest
                                .iter()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)),
                        "invalid {side}.{field}: {report}"
                    );
                }
            }
        }
        report
    }
}

fn single(
    format: Format,
    left: &[u8],
    right: &[u8],
    limits: Value,
    class: &str,
    reason: &str,
) -> Value {
    Comparison {
        format,
        stage: "build",
        left: &[format.main(left)],
        right: &[format.main(right)],
        limits,
    }
    .expect(class, reason)
}

fn format_acceptance(format: Format) {
    let base = format.package(MAIN_NAME, BASE);
    let mtime = format.package(MAIN_NAME, Fixture { mtime: 17, ..BASE });
    let metadata = format.package(
        MAIN_NAME,
        Fixture {
            description: "Different package description",
            ..BASE
        },
    );
    let content = format.package(
        MAIN_NAME,
        Fixture {
            content: OTHER_PAYLOAD,
            ..BASE
        },
    );
    let exact = single(format, &base, &base, Value::Null, "Exact", "exact");
    assert_eq!(exact["left"], exact["right"]);
    let timestamp_only = single(
        format,
        &base,
        &mtime,
        Value::Null,
        "ContainerOnly",
        "gzip_mtime",
    );
    assert_ne!(
        timestamp_only["left"]["original"],
        timestamp_only["right"]["original"]
    );
    for field in ["container", "metadata", "tree"] {
        assert_eq!(
            timestamp_only["left"][field],
            timestamp_only["right"][field]
        );
    }
    let metadata_only = single(
        format,
        &base,
        &metadata,
        Value::Null,
        "Changed",
        "metadata_changed",
    );
    assert_ne!(
        metadata_only["left"]["metadata"],
        metadata_only["right"]["metadata"]
    );
    assert_eq!(
        metadata_only["left"]["tree"],
        metadata_only["right"]["tree"]
    );

    let content_changed = single(
        format,
        &base,
        &content,
        Value::Null,
        "Changed",
        "tree_changed",
    );
    assert_ne!(
        content_changed["left"]["tree"],
        content_changed["right"]["tree"]
    );
}

#[test]
fn rpm_acceptance() {
    format_acceptance(Format::Rpm);
}

#[test]
fn rpm_manifest_accepts_only_a_source_package() {
    let mut source = rpm_fixture::package(MAIN_NAME, BASE);
    // The RPM lead stores the package type as a big-endian u16: 1 means source.
    source[6..8].copy_from_slice(&1_u16.to_be_bytes());
    let artifacts = [Artifact {
        role: "source_package",
        name: "fixture-1-1.src.rpm".into(),
        bytes: &source,
        owner: None,
    }];
    Comparison {
        format: Format::Rpm,
        stage: "build",
        left: &artifacts,
        right: &artifacts,
        limits: Value::Null,
    }
    .expect("Exact", "exact");
}

#[test]
fn deb_acceptance() {
    format_acceptance(Format::Deb);
}

#[test]
fn deb_manifest_rejects_missing_main_package() {
    let format = Format::Deb;
    let binary = format.package(MAIN_NAME, BASE);
    Comparison {
        format,
        stage: "build",
        left: &[Artifact {
            role: "package",
            ..format.main(&binary)
        }],
        right: &[format.main(&binary)],
        limits: Value::Null,
    }
    .expect("Unknown", "invalid_manifest");
}

#[test]
fn arch_acceptance() {
    format_acceptance(Format::Arch);
}

#[test]
fn arch_mtree_binds_the_package_before_classifying_outer_gzip_mtime() {
    let input = Fixture {
        link: Some("fixture"),
        ..BASE
    };
    let mtree = gzip(arch_mtree(input).as_bytes(), 0);
    let tar = arch_tar_with_mtree(input, &mtree);
    let original = gzip(&tar, 0);
    let later = gzip(&tar, 17);
    single(
        Format::Arch,
        &original,
        &original,
        Value::Null,
        "Exact",
        "exact",
    );
    single(
        Format::Arch,
        &original,
        &later,
        Value::Null,
        "ContainerOnly",
        "gzip_mtime",
    );
}

fn assert_invalid_arch_mtree(tar: &[u8], reason: &str) {
    let original = gzip(tar, 0);
    let later = gzip(tar, 17);
    for other in [&original, &later] {
        single(
            Format::Arch,
            &original,
            other,
            Value::Null,
            "Unknown",
            reason,
        );
    }
}

#[test]
fn arch_mtree_with_stale_sha256_or_truncated_gzip_is_unknown() {
    let mtree = gzip(arch_mtree(BASE).as_bytes(), 0);
    let stale = Fixture {
        content: OTHER_PAYLOAD,
        ..BASE
    };
    assert_invalid_arch_mtree(&arch_tar_with_mtree(stale, &mtree), "binding_mismatch");
    assert_invalid_arch_mtree(
        &arch_tar_with_mtree(BASE, &mtree[..mtree.len() - 1]),
        "truncated",
    );
}

#[test]
fn arch_mtree_must_match_package_metadata_paths_and_link_targets() {
    let input = Fixture {
        link: Some("fixture"),
        ..BASE
    };
    let mut declared = arch_mtree(input);
    let mtree = gzip(declared.as_bytes(), 0);
    for changed in [
        Fixture {
            description: "Changed package",
            ..input
        },
        Fixture {
            mode: 0o755,
            ..input
        },
        Fixture {
            link: Some("../lib/fixture"),
            ..input
        },
    ] {
        assert_invalid_arch_mtree(&arch_tar_with_mtree(changed, &mtree), "binding_mismatch");
    }

    let missing = arch_mtree(Fixture {
        link: None,
        ..input
    });
    let missing = gzip(missing.as_bytes(), 0);
    assert_invalid_arch_mtree(&arch_tar_with_mtree(input, &missing), "binding_mismatch");

    mtree_file(&mut declared, "usr/bin/not-in-package", b"absent", 0o644);
    let extra = gzip(declared.as_bytes(), 0);
    assert_invalid_arch_mtree(&arch_tar_with_mtree(input, &extra), "binding_mismatch");
}

#[test]
fn arch_mtree_expansion_and_entries_use_the_shared_budget() {
    let mtree = arch_mtree(BASE);
    let tar = arch_tar_with_mtree(BASE, &gzip(mtree.as_bytes(), 0));
    let left = gzip(&tar, 0);
    let right = gzip(&tar, 17);
    for (limits, reason) in [
        (json!({"expanded_bytes": 2 * tar.len()}), "limit_bytes"),
        // Both inventories and outer tar files use eight entries. Eleven
        // leaves room for the inner declarations on only one side.
        (json!({"entries": 11}), "limit_entries"),
    ] {
        single(Format::Arch, &left, &right, limits, "Unknown", reason);
    }
    single(
        Format::Arch,
        &left,
        &right,
        json!({"expanded_bytes": 2 * (tar.len() + mtree.len()), "entries": 16}),
        "ContainerOnly",
        "gzip_mtime",
    );
}

#[test]
fn apk_acceptance() {
    format_acceptance(Format::Apk);
}

const APK_SIGNATURE_PATH: &str = ".SIGN.RSA.fixture.rsa.pub";
const APK_PAX_TIMES: &[u8] = b"11 ctime=0\n11 atime=0\n";

fn apk_pax_records(records: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (key, value) in records {
        // The byte count includes its own decimal digits and " key=value\n".
        let base = key.len() + value.len() + 3;
        let mut length = base + 1;
        loop {
            let next = base + length.ilog10() as usize + 1;
            if next == length {
                break;
            }
            length = next;
        }
        writeln!(body, "{length} {key}={value}").expect("write fixture PAX record");
    }
    body
}

fn apk_pax_header(tar: &mut tar::Builder<Vec<u8>>, path: &str, body: &[u8]) {
    let mut header = tar::Header::new_ustar();
    // Write the wire name directly to preserve GNU tar's leading "./".
    let name = format!("./PaxHeaders/{path}");
    header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
    header.set_entry_type(tar::EntryType::new(b'x'));
    header.set_mode(0o644);
    header.set_size(body.len() as u64);
    header.set_cksum();
    tar.append(&header, body).expect("write fixture PAX header");
}

fn apk_segment(write: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
    let mut bytes = tar_archive(write);
    // abuild strips the two tar end blocks from signature and control.
    bytes.truncate(bytes.len() - 1024);
    bytes
}

fn apk_checksum(tar: &mut tar::Builder<Vec<u8>>, path: &str, hashed_bytes: &[u8]) {
    let checksum = hex::encode(Sha1::digest(hashed_bytes));
    let pax = apk_pax_records(&[("APK-TOOLS.checksum.SHA1", &checksum)]);
    apk_pax_header(tar, path, &pax);
}

struct SignedApk<'a> {
    fixture: Fixture<'a>,
    name: &'a str,
    version: &'a str,
    signature: &'a [u8],
}

const SIGNED_APK: SignedApk<'static> = SignedApk {
    fixture: Fixture {
        link: Some("fixture"),
        script: Some("#!/bin/sh\nexit 0\n"),
        ..BASE
    },
    name: MAIN_NAME,
    version: "1-r0",
    signature: b"opaque fixture signature",
};

impl SignedApk<'_> {
    fn segments(&self, [signature_pax, control_pax]: [&[&[u8]]; 2]) -> [Vec<u8>; 3] {
        let input = self.fixture;
        let data = gzip(
            &tar_archive(|tar| {
                let path = "usr/bin/fixture";
                let contents = input.content.as_bytes();
                apk_checksum(tar, path, contents);
                regular(tar, path, contents, input.mode);
                if let Some(target) = input.link {
                    let path = "usr/bin/fixture-link";
                    apk_checksum(tar, path, target.as_bytes());
                    link(tar, path, target, tar::EntryType::Symlink, 0o777);
                }
            }),
            0,
        );
        let name = self.name;
        let metadata = format!(
            "pkgname = {name}\npkgver = {}\narch = x86_64\norigin = {MAIN_NAME}\nsize = {}\npkgdesc = {}\ncommit = \ndatahash = {}\n",
            self.version,
            input.content.len(),
            input.description,
            hex::encode(Sha256::digest(&data))
        );
        let signature = apk_segment(|tar| {
            for body in signature_pax {
                apk_pax_header(tar, APK_SIGNATURE_PATH, body);
            }
            regular(tar, APK_SIGNATURE_PATH, self.signature, 0o644);
        });
        let control = apk_segment(|tar| {
            for body in control_pax {
                apk_pax_header(tar, ".PKGINFO", body);
            }
            regular(tar, ".PKGINFO", metadata.as_bytes(), 0o644);
            if let Some(script) = input.script {
                apk_pax_header(tar, ".post-install", APK_PAX_TIMES);
                regular(tar, ".post-install", script.as_bytes(), 0o755);
            }
        });
        [signature, control, data]
    }

    fn package(self) -> Vec<u8> {
        assemble_signed_apk(self.segments([&[APK_PAX_TIMES]; 2]), self.fixture.mtime)
    }
}

fn assemble_signed_apk([signature, control, data]: [Vec<u8>; 3], mtime: u32) -> Vec<u8> {
    let mut package = gzip(&signature, mtime);
    package.extend(gzip(&control, 0));
    package.extend(data);
    package
}

fn compare_signed_apks(left: &[u8], right: &[u8], class: &str, reason: &str) -> Value {
    Comparison {
        format: Format::Apk,
        stage: "signed",
        left: &[Format::Apk.main(left)],
        right: &[Format::Apk.main(right)],
        limits: Value::Null,
    }
    .expect(class, reason)
}

#[test]
fn signed_abuild_apk_classifies_signature_wrapper_and_pax_changes() {
    let base = SIGNED_APK.package();
    compare_signed_apks(&base, &base, "Exact", "exact");

    let mtime = SignedApk {
        fixture: Fixture {
            mtime: 17,
            ..SIGNED_APK.fixture
        },
        ..SIGNED_APK
    }
    .package();
    let report = compare_signed_apks(&base, &mtime, "ContainerOnly", "gzip_mtime");
    assert_ne!(report["left"]["original"], report["right"]["original"]);
    for field in ["container", "metadata", "tree"] {
        assert_eq!(report["left"][field], report["right"][field]);
    }

    let signature = SignedApk {
        signature: b"different opaque signature",
        ..SIGNED_APK
    }
    .package();
    compare_signed_apks(&base, &signature, "Changed", "signature_changed");

    let records = apk_pax_records(&[("ctime", "1"), ("atime", "0")]);
    let pax = assemble_signed_apk(SIGNED_APK.segments([&[&records], &[APK_PAX_TIMES]]), 0);
    compare_signed_apks(&base, &pax, "Changed", "signature_changed");
}

#[test]
fn signed_abuild_apk_classifies_metadata_and_install_tree_changes() {
    let base = SIGNED_APK.package();
    let records = apk_pax_records(&[("ctime", "0"), ("atime", "0"), ("uid", "1")]);
    let pax = assemble_signed_apk(SIGNED_APK.segments([&[APK_PAX_TIMES], &[&records]]), 0);
    compare_signed_apks(&base, &pax, "Changed", "metadata_changed");

    for changed in [
        SignedApk {
            fixture: Fixture {
                description: "Changed package description",
                ..SIGNED_APK.fixture
            },
            ..SIGNED_APK
        },
        SignedApk {
            fixture: Fixture {
                script: Some("#!/bin/sh\n: > \"$TMPDIR/executed-script\"\n"),
                ..SIGNED_APK.fixture
            },
            ..SIGNED_APK
        },
    ] {
        compare_signed_apks(&base, &changed.package(), "Changed", "metadata_changed");
    }

    for fixture in [
        Fixture {
            content: OTHER_PAYLOAD,
            ..SIGNED_APK.fixture
        },
        Fixture {
            mode: 0o755,
            ..SIGNED_APK.fixture
        },
        Fixture {
            link: Some("../lib/fixture"),
            ..SIGNED_APK.fixture
        },
    ] {
        let changed = SignedApk {
            fixture,
            ..SIGNED_APK
        }
        .package();
        compare_signed_apks(&base, &changed, "Changed", "tree_changed");
    }
}

#[test]
fn signed_abuild_apk_classifies_version_and_split_set_changes() {
    let base = SIGNED_APK.package();
    let version = SignedApk {
        version: "1-r1",
        ..SIGNED_APK
    }
    .package();
    // Keep the inventory name fixed so the embedded version is the difference.
    compare_signed_apks(&base, &version, "Changed", "identity_changed");

    let format = Format::Apk;
    let split = SignedApk {
        name: "fixture-tools",
        ..SIGNED_APK
    }
    .package();
    Comparison {
        format,
        stage: "signed",
        left: &[format.main(&base)],
        right: &[
            format.main(&base),
            Artifact {
                role: "package",
                name: format.artifact("fixture-tools"),
                bytes: &split,
                owner: None,
            },
        ],
        limits: Value::Null,
    }
    .expect("Changed", "set_changed");
}

#[test]
fn signed_abuild_apk_rejects_bad_local_pax_records_in_signature_and_control() {
    let other = apk_pax_records(&[("mtime", "1")]);
    let valid = [APK_PAX_TIMES];
    let unsupported = [
        ("path", ".PKGINFO"),
        ("linkpath", "fixture"),
        ("size", "1"),
        (
            "APK-TOOLS.checksum.SHA1",
            "0123456789012345678901234567890123456789",
        ),
        ("foo", "1"),
    ]
    .map(|record| apk_pax_records(&[record]));
    let duplicate_key = apk_pax_records(&[("ctime", "0"), ("ctime", "1")]);
    let empty_value = apk_pax_records(&[("ctime", "")]);
    let over_limit = apk_pax_records(&[("comment", &"a".repeat(64 * 1024))]);

    for segment in 0..2 {
        let check = |records: &[&[u8]], reason| {
            let mut pax = [valid.as_slice(); 2];
            pax[segment] = records;
            let package = assemble_signed_apk(SIGNED_APK.segments(pax), 0);
            compare_signed_apks(&package, &package, "Unknown", reason);
        };
        for invalid in &unsupported {
            check(&[invalid], "unsupported");
        }
        check(&[b""], "unsupported");
        check(&[&duplicate_key], "duplicate_key");
        check(&[valid[0], &other], "duplicate_key");
        check(&[b"99 ctime=0\n"], "malformed");
        check(&[&empty_value], "malformed");
        check(&[&over_limit], "limit_bytes");
    }
}

#[test]
fn signed_abuild_apk_rejects_dangling_local_pax_in_signature_and_control() {
    for (segment, path) in [APK_SIGNATURE_PATH, ".PKGINFO"].into_iter().enumerate() {
        for (end_blocks, reason) in [(false, "truncated"), (true, "malformed")] {
            let mut segments = SIGNED_APK.segments([&[APK_PAX_TIMES]; 2]);
            let write = |tar: &mut tar::Builder<Vec<u8>>| apk_pax_header(tar, path, APK_PAX_TIMES);
            segments[segment] = if end_blocks {
                tar_archive(write)
            } else {
                apk_segment(write)
            };
            let package = assemble_signed_apk(segments, 0);
            compare_signed_apks(&package, &package, "Unknown", reason);
        }
    }
}

#[test]
fn collection_detects_membership_changes_and_duplicate_package_identities() {
    let format = Format::Rpm;
    let main = format.package(MAIN_NAME, BASE);
    let sub = format.package("fixture-tools", BASE);
    let debug = format.package("fixture-debuginfo", BASE);
    let extra = |name, bytes| Artifact {
        role: "package",
        name: format.artifact(name),
        bytes,
        owner: None,
    };

    let only_main = [format.main(&main)];
    let with_sub = [format.main(&main), extra("fixture-tools", &sub)];
    let with_debug = [
        extra("fixture-debuginfo", &debug),
        format.main(&main),
        extra("fixture-tools", &sub),
    ];
    let reordered = [
        extra("fixture-tools", &sub),
        extra("fixture-debuginfo", &debug),
        format.main(&main),
    ];
    let duplicate = [
        extra("fixture-debuginfo", &debug),
        extra("fixture-copy", &debug),
        format.main(&main),
    ];
    let compare = |left, right, class, reason| {
        Comparison {
            format,
            stage: "build",
            left,
            right,
            limits: Value::Null,
        }
        .expect(class, reason);
    };
    compare(&only_main[..], &with_sub[..], "Changed", "set_changed");
    compare(&with_sub, &only_main, "Changed", "set_changed");
    compare(&with_sub, &with_debug, "Changed", "set_changed");
    compare(&with_debug, &with_sub, "Changed", "set_changed");
    compare(&with_debug, &reordered, "Exact", "exact");
    compare(&with_debug, &duplicate, "Unknown", "duplicate_key");
}

#[test]
fn deb_source_declaration_binds_the_source_archive_bytes() {
    const DSC: &str = "fixture_1-1.dsc";
    const SOURCE: &str = "fixture_1.orig.tar.gz";

    let format = Format::Deb;
    let binary = format.package(MAIN_NAME, BASE);
    let tar = tar_archive(|tar| regular(tar, "fixture-1/README", PAYLOAD.as_bytes(), 0o644));
    let original = gzip(&tar, 0);
    let other_mtime = gzip(&tar, 17);
    let declaration = |archive: &[u8]| {
        let size = archive.len();
        format!(
            "Format: 3.0 (quilt)\nSource: fixture\nVersion: 1-1\n\
             Files:\n {} {size} {SOURCE}\n\
             Checksums-Sha1:\n {} {size} {SOURCE}\n\
             Checksums-Sha256:\n {} {size} {SOURCE}\n",
            hex::encode(Md5::digest(archive)),
            hex::encode(Sha1::digest(archive)),
            hex::encode(Sha256::digest(archive)),
        )
    };
    let dsc = declaration(&original);
    let updated_dsc = declaration(&other_mtime);
    let inventory = |declaration, archive| {
        [
            format.main(&binary),
            Artifact {
                role: "source_package",
                name: DSC.into(),
                bytes: declaration,
                owner: None,
            },
            Artifact {
                role: "source_package",
                name: SOURCE.into(),
                bytes: archive,
                owner: Some(DSC),
            },
        ]
    };
    let left = inventory(dsc.as_bytes(), &original);
    let stale = inventory(dsc.as_bytes(), &other_mtime);
    let consistent = inventory(updated_dsc.as_bytes(), &other_mtime);
    let compare = |right, class, reason| {
        Comparison {
            format,
            stage: "build",
            left: &left,
            right,
            limits: Value::Null,
        }
        .expect(class, reason);
    };
    compare(&left, "Exact", "exact");
    compare(&stale, "Unknown", "binding_mismatch");
    compare(&consistent, "Changed", "side_file_changed");
}

#[test]
fn arch_source_archive_is_parsed_and_its_unbound_gzip_mtime_can_change() {
    let format = Format::Arch;
    let binary = format.package(MAIN_NAME, BASE);
    let tar = tar_archive(|tar| {
        regular(
            tar,
            "fixture/.SRCINFO",
            b"pkgbase = fixture\n\tpkgver = 1\n\tpkgrel = 1\n\tarch = x86_64\n\npkgname = fixture\n",
            0o644,
        );
        regular(
            tar,
            "fixture/PKGBUILD",
            b"pkgname=fixture\npkgver=1\npkgrel=1\narch=(x86_64)\n",
            0o644,
        );
    });
    let original = gzip(&tar, 0);
    let mtime = gzip(&tar, 17);
    let inventory = |bytes| {
        [
            format.main(&binary),
            Artifact {
                role: "source_package",
                name: "fixture-1-1.src.tar.gz".into(),
                bytes,
                owner: None,
            },
        ]
    };
    Comparison {
        format,
        stage: "build",
        left: &inventory(&original),
        right: &inventory(&mtime),
        limits: Value::Null,
    }
    .expect("ContainerOnly", "gzip_mtime");

    let [main, source] = inventory(&original);
    let wrong_source_name = [
        main,
        Artifact {
            name: format.artifact("fixture-source"),
            ..source
        },
    ];
    let wrong_binary_name = [Artifact {
        name: "fixture-1-1.src.tar.gz".into(),
        ..format.main(&binary)
    }];
    for wrong_name in [wrong_source_name.as_slice(), wrong_binary_name.as_slice()] {
        Comparison {
            format,
            stage: "build",
            left: wrong_name,
            right: wrong_name,
            limits: Value::Null,
        }
        .expect("Unknown", "invalid_identity");
    }
}

#[test]
fn arch_binary_nested_srcinfo_is_an_install_file() {
    let package = |contents: &[u8]| {
        let tar = tar_archive(|tar| {
            regular(tar, "opt/.SRCINFO", contents, 0o644);
            arch_entries(tar, MAIN_NAME, BASE);
        });
        gzip(&tar, 0)
    };
    let cases: [(&[u8], &[u8]); 2] = [
        (b"\0opaque install data", b"\0changed install data"),
        (
            b"pkgbase = opt\n\tpkgver = 1\n\tpkgrel = 1\n\npkgname = opt\n",
            b"pkgbase = opt\n\tpkgver = 2\n\tpkgrel = 1\n\npkgname = opt\n",
        ),
    ];
    for (original, changed) in cases {
        let original = package(original);
        let changed = package(changed);
        single(
            Format::Arch,
            &original,
            &original,
            Value::Null,
            "Exact",
            "exact",
        );
        single(
            Format::Arch,
            &original,
            &changed,
            Value::Null,
            "Changed",
            "tree_changed",
        );
    }
}

#[test]
fn detached_signature_changes_and_prevents_gzip_timestamp_normalization() {
    let format = Format::Arch;
    let package = format.package(MAIN_NAME, BASE);
    let mtime = format.package(MAIN_NAME, Fixture { mtime: 17, ..BASE });
    let owner = format.artifact(MAIN_NAME);
    let signature = |bytes| Artifact {
        role: "signature",
        name: format!("{owner}.sig"),
        bytes,
        owner: Some(&owner),
    };
    let old_signature = b"opaque signature evidence".as_slice();
    let old = [format.main(&package), signature(old_signature)];
    let new = [
        format.main(&package),
        signature(b"different opaque signature evidence".as_slice()),
    ];
    let stale = [format.main(&mtime), signature(old_signature)];
    let compare = |left, right, class, reason| {
        Comparison {
            format,
            stage: "signed",
            left,
            right,
            limits: Value::Null,
        }
        .expect(class, reason);
    };
    compare(&old, &old, "Exact", "exact");
    compare(&old, &new, "Changed", "signature_changed");
    compare(&old, &stale, "Unknown", "binding_mismatch");

    let sub = format.package("fixture-extra", BASE);
    let sub_name = format.artifact("fixture-extra");
    let misleading_inventory = |bytes| {
        [
            format.main(bytes),
            Artifact {
                role: "package",
                name: sub_name.clone(),
                bytes: &sub,
                owner: None,
            },
            Artifact {
                role: "auxiliary",
                owner: Some(&sub_name),
                ..signature(old_signature)
            },
        ]
    };
    compare(
        &misleading_inventory(&package),
        &misleading_inventory(&mtime),
        "Unknown",
        "binding_mismatch",
    );
}

#[test]
fn mode_and_symlink_target_are_install_tree_changes() {
    let format = Format::Arch;
    let input = Fixture {
        link: Some("fixture"),
        ..BASE
    };
    let base = format.package(MAIN_NAME, input);
    for changed in [
        Fixture {
            mode: 0o755,
            ..input
        },
        Fixture {
            link: Some("../lib/fixture"),
            ..input
        },
    ] {
        let changed = format.package(MAIN_NAME, changed);
        single(
            format,
            &base,
            &changed,
            Value::Null,
            "Changed",
            "tree_changed",
        );
    }
}

#[test]
fn a_hardlink_is_not_equivalent_to_a_second_copy() {
    let tar = |hardlink| {
        tar_archive(|tar| {
            arch_entries(tar, MAIN_NAME, BASE);
            let alias = "usr/bin/fixture-alias";
            if hardlink {
                link(
                    tar,
                    alias,
                    "usr/bin/fixture",
                    tar::EntryType::Link,
                    BASE.mode,
                );
            } else {
                regular(tar, alias, PAYLOAD.as_bytes(), BASE.mode);
            }
        })
    };
    single(
        Format::Arch,
        &gzip(&tar(false), 0),
        &gzip(&tar(true), 0),
        Value::Null,
        "Changed",
        "tree_changed",
    );
}

#[test]
fn package_scripts_are_not_ignored() {
    for format in [Format::Rpm, Format::Deb, Format::Arch, Format::Apk] {
        let script = |script| {
            format.package(
                MAIN_NAME,
                Fixture {
                    script: Some(script),
                    ..BASE
                },
            )
        };
        single(
            format,
            &script("#!/bin/sh\nprintf 'private payload marker: script\\n'\n"),
            &script("#!/bin/sh\n: > \"$TMPDIR/executed-script\"\n"),
            Value::Null,
            "Changed",
            "metadata_changed",
        );
    }
}

#[test]
fn incomplete_and_trailing_archives_are_not_exact_even_with_matching_digests() {
    let format = Format::Arch;
    let mut truncated = format.package(MAIN_NAME, BASE);
    let mut trailing = truncated.clone();
    truncated.truncate(truncated.len() - 1);
    trailing.extend_from_slice(b"unconsumed trailing data");
    single(
        format,
        &truncated,
        &truncated,
        Value::Null,
        "Unknown",
        "truncated",
    );
    single(
        format,
        &trailing,
        &trailing,
        Value::Null,
        "Unknown",
        "trailing_data",
    );

    // Valid gzip checksums do not excuse an invalid inner tar boundary.
    let mut tar = arch_tar(MAIN_NAME, BASE);
    tar.truncate(tar.len() - 512);
    let inner_truncated = gzip(&tar, 0);
    single(
        format,
        &inner_truncated,
        &inner_truncated,
        Value::Null,
        "Unknown",
        "truncated",
    );
    tar.extend_from_slice(&[0; 512]);
    tar.extend_from_slice(b"unconsumed tar data");
    let inner_trailing = gzip(&tar, 0);
    single(
        format,
        &inner_trailing,
        &inner_trailing,
        Value::Null,
        "Unknown",
        "trailing_data",
    );
}

#[test]
fn apk_data_digest_binds_even_the_gzip_timestamp() {
    let format = Format::Apk;
    let data = apk_data(BASE, 0);
    let original = apk(MAIN_NAME, BASE, &data);
    let changed_data = apk_data(BASE, 17);
    let mut stale = original[..original.len() - data.len()].to_vec();
    stale.extend_from_slice(&changed_data);
    single(
        format,
        &original,
        &stale,
        Value::Null,
        "Unknown",
        "binding_mismatch",
    );
}

#[test]
fn expanded_byte_budget_is_shared_by_members_and_by_sides() {
    let format = Format::Deb;
    let (control, data) = deb_sections(MAIN_NAME, BASE);
    let one_side = control.len() + data.len();
    let left = deb(&gzip(&control, 0), &gzip(&data, 0));
    let right = deb(&gzip(&control, 17), &gzip(&data, 0));
    for budget in [control.len().max(data.len()), one_side] {
        single(
            format,
            &left,
            &right,
            json!({"expanded_bytes": budget}),
            "Unknown",
            "limit_bytes",
        );
    }
    single(
        format,
        &left,
        &right,
        json!({"expanded_bytes": 2 * one_side}),
        "ContainerOnly",
        "gzip_mtime",
    );
}

#[test]
fn entry_budget_does_not_reset_between_inputs() {
    let format = Format::Arch;
    let left = format.package(MAIN_NAME, BASE);
    let right = format.package(MAIN_NAME, Fixture { mtime: 17, ..BASE });
    single(
        format,
        &left,
        &right,
        json!({"entries": 5}),
        "Unknown",
        "limit_entries",
    );
    single(
        format,
        &left,
        &right,
        json!({"entries": 6}),
        "ContainerOnly",
        "gzip_mtime",
    );
}

#[test]
fn invalid_member_names_are_not_exact() {
    for name in [b"../escape".as_slice(), b"/absolute", b"dir//alias"] {
        let tar = tar_archive(|tar| {
            arch_entries(tar, MAIN_NAME, BASE);
            let mut header = tar::Header::new_ustar();
            header.set_mode(0o644);
            header.set_size(1);
            header.as_mut_bytes()[..name.len()].copy_from_slice(name);
            header.set_cksum();
            tar.append(&header, &b"x"[..])
                .expect("append fixture path verbatim");
        });
        let bytes = gzip(&tar, 0);
        single(
            Format::Arch,
            &bytes,
            &bytes,
            Value::Null,
            "Unknown",
            "malformed",
        );
    }
}

#[test]
fn unlisted_and_linked_inputs_cannot_supply_evidence() {
    let dir = tempfile::tempdir().expect("create fixture root");
    let format = Format::Arch;
    let bytes = format.package(MAIN_NAME, BASE);
    let files = [format.main(&bytes)];
    let manifest_side = |side| {
        manifest(
            dir.path(),
            side,
            format,
            "build",
            format.arch(),
            &files,
            &Value::Null,
        )
    };
    let left = manifest_side("left");
    let right = manifest_side("right");
    let left_dir = dir.path().join("left-private-artifacts");
    let right_file = dir
        .path()
        .join("right-private-artifacts")
        .join(&files[0].name);
    let extra = left_dir.join("undeclared");
    let assert_unsound_input = || {
        let output = diagnostic_command()
            .arg("--left")
            .arg(&left)
            .arg("--right")
            .arg(&right)
            .output()
            .expect("run ubs-package-diff");
        assert!(output.status.success());
        let report: Value = serde_json::from_slice(&output.stdout).expect("read report");
        assert_eq!(report["class"], "Unknown");
        assert_eq!(report["reason"], "inventory_mismatch");
    };
    fs::write(&extra, b"unlisted").expect("write undeclared file");
    assert_unsound_input();
    fs::remove_file(&extra).expect("remove undeclared file");
    let left_file = left_dir.join(&files[0].name);
    fs::remove_file(&left_file).expect("replace fixture artifact");
    std::os::unix::fs::symlink(&right_file, left_file).expect("link fixture artifact");
    assert_unsound_input();
    assert_eq!(
        fs::read(right_file).expect("read symlink target"),
        files[0].bytes
    );
}

#[test]
fn inherited_descriptor_is_rejected_before_inspecting_inputs() {
    let dir = tempfile::tempdir().expect("create fixture root");
    let format = Format::Arch;
    let bytes = format.package(MAIN_NAME, BASE);
    let files = [format.main(&bytes)];
    let manifest_side = |side| {
        manifest(
            dir.path(),
            side,
            format,
            "build",
            format.arch(),
            &files,
            &Value::Null,
        )
    };
    let left = manifest_side("left");
    let right = manifest_side("right");
    let output = Command::new("/bin/bash")
        .env_clear()
        .args([
            "-c",
            r#"exec 9</dev/null; exec "$@""#,
            "package-diff-fixture",
            env!("CARGO_BIN_EXE_ubs-package-diff"),
        ])
        .arg("--left")
        .arg(left)
        .arg("--right")
        .arg(right)
        .output()
        .expect("run CLI with an inheritable descriptor");
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).expect("read report");
    assert_eq!(report["class"], "Unknown");
    assert_eq!(report["reason"], "isolation");
    assert!(report["left"].is_null() && report["right"].is_null());
}
