//! Native index and signature oracles for the real binary corpus.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use md5::Md5;
use pgp::composed::{Deserializable as _, SignedPublicKey};
use pgp::ser::Serialize as _;
use roxmltree::{Document, Node};
use sha2::{Digest as _, Sha256};
use tar::Archive;
use ubs_model::types::RepoStateCode::Finished;
use ubs_storage_client::sign::proto::SignatureType;

use crate::apk::{apk_key, download, signed_package, split_member, unpack_index};
use crate::binary_corpus::{Sample, image, samples};
use crate::common::{ARM, Fixture, PROJECT, X86};
use crate::unsupported_policy::set_policy;

const ARCH_DB: &str = "Test_Core.db";
const APK_INDEX: &str = "APKINDEX.tar.gz";

fn load(format: &str) -> Result<Vec<Sample>> {
    let packages: Vec<_> = samples()?
        .into_iter()
        .filter(|sample| sample.format == format)
        .collect();
    ensure!(!packages.is_empty(), "missing {format} corpus packages");
    Ok(packages)
}

fn filename(sample: &Sample) -> Result<&str> {
    sample
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| format!("non-UTF-8 corpus filename: {}", sample.path.display()))
}

fn run(command: &mut Command) -> Result<Vec<u8>> {
    command.env("LC_ALL", "C");
    let output = command
        .output()
        .with_context(|| format!("starting {command:?}"))?;
    ensure!(
        output.status.success(),
        "{command:?} exited with {}:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn container(repository: &str, input: &Path) -> Command {
    let mut command = Command::new("docker");
    command
        .args(["run", "--rm", "--network", "none", "-v"])
        .arg(format!("{}:/repo:ro", input.display()))
        .arg(image(repository));
    command
}

fn with_gpgv(f: &Fixture, verify: impl FnOnce(&mut Command) -> Result<()>) -> Result<()> {
    let keyring = tempfile::tempdir()?;
    let key_path = keyring.path().join("project.gpg");
    let (key, _) = SignedPublicKey::from_string(f.signer.public_key())?;
    key.to_writer(&mut File::create(&key_path)?)?;
    let mut gpgv = Command::new("gpgv");
    gpgv.arg("--homedir")
        .arg(keyring.path())
        .arg("--keyring")
        .arg(key_path);
    verify(&mut gpgv)
}

fn verify_detached(f: &Fixture, path: &Path, signature: &Path) -> Result<()> {
    with_gpgv(f, |gpgv| {
        run(gpgv.arg(signature).arg(path))?;
        Ok(())
    })
}

fn inputs<'a>(packages: &'a [Sample], contents: &'a [Vec<u8>]) -> Result<Vec<(&'a str, &'a [u8])>> {
    packages
        .iter()
        .zip(contents)
        .map(|(sample, bytes)| Ok((filename(sample)?, bytes.as_slice())))
        .collect()
}

fn read_packages(packages: &[Sample]) -> Result<Vec<Vec<u8>>> {
    packages
        .iter()
        .map(|sample| fs::read(&sample.path).with_context(|| sample.path.display().to_string()))
        .collect()
}

fn child<'a, 'input>(node: Node<'a, 'input>, tag: &str) -> Result<Node<'a, 'input>> {
    node.children()
        .find(|node| node.has_tag_name(tag))
        .with_context(|| format!("missing <{tag}> in <{}>", node.tag_name().name()))
}

#[tokio::test]
#[ignore = "requires createrepo_c, gpgv, and the binary corpus"]
async fn corpus_rpm_md_matches_native_identities_and_verifies() -> Result<()> {
    let packages = load("rpm")?;
    let contents = read_packages(&packages)?;
    let f = Fixture::start_with_arches(&[X86]).await?;
    f.replace(X86, 1, &inputs(&packages, &contents)?, Finished)
        .await?;
    // Index the unchanged upstream RPMs so primary checksums can match the
    // manifest; the package re-signing path is covered by the repostore corpus.
    f.with_tool("createrepo_c").publish(f.id, None).await?;

    let tree = f.current()?.join("tree");
    let repomd = tree.join("repodata/repomd.xml");
    verify_detached(&f, &repomd, &repomd.with_added_extension("asc"))?;
    let document = fs::read_to_string(repomd)?;
    let document = Document::parse(&document)?;
    let primary = document
        .root_element()
        .children()
        .find(|node| node.has_tag_name("data") && node.attribute("type") == Some("primary"))
        .context("missing primary metadata in repomd.xml")?;
    let href = child(primary, "location")?
        .attribute("href")
        .context("missing primary metadata href")?;
    let compressed = fs::read(tree.join(href))?;
    let checksum = child(primary, "checksum")?;
    assert_eq!(checksum.attribute("type"), Some("sha256"));
    assert_eq!(
        checksum.text(),
        Some(hex::encode(Sha256::digest(&compressed)).as_str())
    );
    let mut xml = String::new();
    GzDecoder::new(compressed.as_slice()).read_to_string(&mut xml)?;

    let mut expected = BTreeMap::new();
    for sample in &packages {
        let path = format!("{}/{}", sample.arch, filename(sample)?);
        ensure!(
            expected.insert(path, sample).is_none(),
            "duplicate RPM location"
        );
    }
    let document = Document::parse(&xml)?;
    for rpm in document
        .root_element()
        .children()
        .filter(|n| n.has_tag_name("package"))
    {
        let href = child(rpm, "location")?
            .attribute("href")
            .context("RPM location without href")?;
        let sample = expected
            .remove(href)
            .with_context(|| format!("unexpected or duplicate RPM location: {href}"))?;
        assert_eq!(
            child(rpm, "name")?.text(),
            Some(sample.name.as_str()),
            "{href}"
        );
        assert_eq!(
            child(rpm, "arch")?.text(),
            Some(sample.arch.as_str()),
            "{href}"
        );
        let version = child(rpm, "version")?;
        let epoch = version.attribute("epoch").context("missing RPM epoch")?;
        assert_eq!(epoch.parse::<u64>()?, sample.epoch, "{href}");
        assert_eq!(
            version.attribute("ver"),
            Some(sample.version.as_str()),
            "{href}"
        );
        assert_eq!(
            version.attribute("rel"),
            Some(sample.release.as_str()),
            "{href}"
        );
        let checksum = child(rpm, "checksum")?;
        assert_eq!(checksum.attribute("type"), Some("sha256"), "{href}");
        assert_eq!(checksum.text(), Some(sample.sha256.as_str()), "{href}");
        assert_eq!(
            hex::encode(Sha256::digest(fs::read(tree.join(href))?)),
            sample.sha256,
            "{href}"
        );
    }
    assert!(expected.is_empty(), "missing RPMs: {:?}", expected.keys());
    f.close().await;
    Ok(())
}

type Record<'a> = BTreeMap<&'a str, &'a str>;
type Records<'a> = BTreeMap<&'a str, Record<'a>>;

fn records<'a>(text: &'a str, identity: &str, fields: &[&str]) -> Result<Records<'a>> {
    let mut records = BTreeMap::new();
    for paragraph in text.split("\n\n").filter(|row| !row.is_empty()) {
        let mut record = BTreeMap::new();
        for (field, value) in paragraph.lines().filter_map(|line| line.split_once(':')) {
            if fields.is_empty() || fields.contains(&field) {
                let value = value.trim();
                let value = if field == "Filename" {
                    value.strip_prefix("./").unwrap_or(value)
                } else {
                    value
                };
                ensure!(
                    record.insert(field, value).is_none(),
                    "duplicate {field}: {paragraph}"
                );
            }
        }
        let key = *record
            .get(identity)
            .with_context(|| format!("missing {identity}: {paragraph}"))?;
        ensure!(
            records.insert(key, record).is_none(),
            "duplicate record {key}"
        );
    }
    Ok(records)
}

fn compare<K: Ord + std::fmt::Debug, V: PartialEq + std::fmt::Debug>(
    actual: &BTreeMap<K, V>,
    expected: &BTreeMap<K, V>,
) {
    assert_eq!(actual.len(), expected.len(), "record count");
    for (key, native) in expected {
        assert_eq!(actual.get(key), Some(native), "native parity for {key:?}");
    }
}

#[tokio::test]
#[ignore = "requires dpkg-scanpackages, gpgv, and the binary corpus"]
async fn corpus_debian_packages_match_native_and_release_verifies() -> Result<()> {
    const FIELDS: &[&str] = &[
        "Package",
        "Version",
        "Architecture",
        "Size",
        "SHA256",
        "Filename",
        "Source",
    ];

    let packages = load("deb")?;
    let contents = read_packages(&packages)?;
    let native = tempfile::tempdir()?;
    let f = Fixture::start().await?;
    let mut amd64 = Vec::new();
    let mut arm64 = Vec::new();
    for (sample, (name, bytes)) in packages.iter().zip(inputs(&packages, &contents)?) {
        match sample.arch.as_str() {
            "amd64" | "all" => amd64.push((name, bytes)),
            "arm64" => arm64.push((name, bytes)),
            arch => anyhow::bail!("unexpected architecture for Debian corpus: {arch} ({name})"),
        }
        // APT publication keeps debug artifacts downloadable but omits them
        // from Packages. Give the native oracle the same installable inputs.
        if !sample.name.ends_with("-dbgsym") && !name.ends_with(".ddeb") {
            let dir = native.path().join(&sample.arch);
            fs::create_dir_all(&dir)?;
            fs::write(dir.join(name), bytes)?;
        }
    }
    for (arch, results) in [(X86, amd64), (ARM, arm64)] {
        f.replace(arch, 1, &results, Finished).await?;
    }
    set_policy(&f, ["dsc", "deb", "debian"], &[X86, ARM]).await?;
    f.publisher.publish(f.id, None).await?;

    let tree = f.current()?.join("tree");
    let release = tree.join("Release");
    verify_detached(&f, &release, &tree.join("Release.gpg"))?;
    with_gpgv(&f, |gpgv| {
        let cleartext = run(gpgv.args(["--output", "-"]).arg(tree.join("InRelease")))?;
        // gpgv includes the framing LF before the signature armor in its output.
        let body = cleartext
            .strip_suffix(b"\n")
            .context("missing OpenPGP cleartext framing newline in gpgv output")?;
        assert_eq!(body, fs::read(&release)?, "verified InRelease body");
        Ok(())
    })?;
    let expected = String::from_utf8(run(Command::new("dpkg-scanpackages")
        .args(["--multiversion", "."])
        .current_dir(native.path()))?)?;
    let actual = fs::read_to_string(tree.join("Packages"))?;
    let actual = records(&actual, "Filename", FIELDS)?;
    let expected = records(&expected, "Filename", FIELDS)?;
    compare(&actual, &expected);
    for sample in &packages {
        let path = format!("{}/{}", sample.arch, filename(sample)?);
        assert_eq!(
            hex::encode(Sha256::digest(fs::read(tree.join(&path))?)),
            sample.sha256,
            "{path}"
        );
    }
    f.close().await;
    Ok(())
}

fn archive_file<R: Read>(archive: R, filename: &str) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for entry in Archive::new(GzDecoder::new(archive)).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.file_name().is_none_or(|name| name != filename) {
            continue;
        }
        ensure!(entry.header().entry_type().is_file(), "non-file {path:?}");
        let mut text = String::new();
        entry.read_to_string(&mut text)?;
        let path = path.to_str().context("non-UTF-8 index entry")?;
        let path = path.strip_prefix("./").unwrap_or(path);
        ensure!(
            files.insert(path.to_owned(), text).is_none(),
            "duplicate {path}"
        );
    }
    Ok(files)
}

fn arch_desc(text: &str) -> Result<Record<'_>> {
    let mut fields = BTreeMap::new();
    for section in text.trim_end_matches('\n').split("\n\n") {
        let (field, value) = section.split_once('\n').context("missing desc value")?;
        ensure!(
            fields.insert(field, value).is_none(),
            "duplicate desc section {field}"
        );
    }
    Ok(fields)
}

#[tokio::test]
#[ignore = "requires Docker with pinned Arch Linux, gpgv, and the binary corpus"]
async fn corpus_arch_desc_matches_repo_add_and_db_signature_verifies() -> Result<()> {
    let packages = load("arch")?;
    let contents = read_packages(&packages)?;
    let f = Fixture::start_with_arches(&[X86]).await?;
    let client = f.signer.client();
    let prepared = client.prepare(PROJECT, SignatureType::Binary, None).await?;
    let mut signatures = Vec::new();
    let mut results = inputs(&packages, &contents)?;
    for &(name, bytes) in &results {
        signatures.push((
            format!("{name}.sig"),
            prepared
                .clone()
                .digest(bytes)?
                .sign(&client)
                .await?
                .to_binary()?,
        ));
    }
    results.extend(
        signatures
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
    );
    f.replace(X86, 1, &results, Finished).await?;
    set_policy(&f, ["arch", "arch", "arch"], &[X86]).await?;
    f.publisher.publish(f.id, None).await?;

    let tree = f.current()?.join("tree").join(X86);
    let db = tree.join(ARCH_DB);
    verify_detached(&f, &db, &db.with_added_extension("sig"))?;
    let repo_add = r#"
repo-add --include-sigs /tmp/native.db.tar.gz "$@" >&2
cat /tmp/native.db.tar.gz
"#;
    let mut native = container("archlinux", &f.build(X86));
    native.args(["sh", "-euc", repo_add, "corpus-repo-add"]);
    for sample in &packages {
        native.arg(format!("/repo/{}", filename(sample)?));
    }
    let expected = archive_file(run(&mut native)?.as_slice(), "desc")?;
    let actual = archive_file(BufReader::new(File::open(db)?), "desc")?;
    assert_eq!(
        expected.len(),
        packages.len(),
        "repo-add omitted some corpus packages"
    );
    assert_eq!(actual.len(), expected.len(), "Arch index record count");
    for (path, native) in expected {
        let expected = arch_desc(&native)?;
        let mut actual = arch_desc(
            actual
                .get(&path)
                .with_context(|| format!("missing {path}"))?,
        )?;
        // repo-add no longer emits MD5SUM. Check this extra compatibility
        // field against the compressed package before comparing the rest.
        if !expected.contains_key("%MD5SUM%") {
            let name = expected.get("%FILENAME%").context("repo-add FILENAME")?;
            let hash = hex::encode(Md5::digest(fs::read(tree.join(*name))?));
            assert_eq!(actual.remove("%MD5SUM%"), Some(hash.as_str()), "{path}");
        }
        assert_eq!(actual, expected, "native parity for {path}");
    }
    f.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker with pinned Alpine and the binary corpus"]
async fn corpus_apk_index_matches_native_and_installs_with_only_the_project_key() -> Result<()> {
    let packages = load("apk")?;
    let contents = read_packages(&packages)?;
    let f = Fixture::start_with_arches(&[X86]).await?;
    let key = apk_key(&f.signer).await?;
    let native = tempfile::tempdir()?;
    let mut signed = Vec::new();
    for (name, bytes) in inputs(&packages, &contents)? {
        fs::write(native.path().join(name), bytes)?;
        let (_, payload) = split_member(bytes)?;
        let (_, data) = split_member(payload)?;
        let control = &payload[..payload.len() - data.len()];
        signed.push(signed_package(&f.signer, control, data).await?);
    }
    f.replace(X86, 1, &inputs(&packages, &signed)?, Finished)
        .await?;
    set_policy(&f, ["apk", "apk", "apk"], &[X86]).await?;
    f.publisher.publish(f.id, None).await?;

    let index = download(&f, &format!("{X86}/{APK_INDEX}")).await?;
    assert_eq!(
        download(&f, &format!("{X86}/{}", key.key_name())).await?,
        key.to_pem()?.as_bytes()
    );
    let actual = unpack_index(&index, &key)?;
    let oracle = r#"
apk --no-network --allow-untrusted --repositories-file /dev/null \
    index --rewrite-arch x86_64 -o /tmp/native.tar.gz /repo/*.apk >&2
cat /tmp/native.tar.gz
"#;
    let expected = run(container("alpine", native.path()).args(["sh", "-euc", oracle]))?;
    let expected = archive_file(expected.as_slice(), "APKINDEX")?;
    let expected = expected
        .get("APKINDEX")
        .context("native APKINDEX tar entry")?;
    let mut expected = records(expected, "P", &[])?;
    let mut actual = records(&actual, "P", &[])?;
    // Only the signature segment was replaced. It changes compressed size,
    // not the signed control member or the package metadata it carries.
    for (sample, (original, published)) in packages.iter().zip(contents.iter().zip(&signed)) {
        let record = |records: &mut Records<'_>, size: usize| -> Result<()> {
            let fields = records
                .get_mut(sample.name.as_str())
                .with_context(|| format!("missing APK record for {}", sample.name))?;
            assert_eq!(
                fields
                    .remove("S")
                    .context("APK compressed size")?
                    .parse::<usize>()?,
                size,
                "{}",
                sample.name
            );
            Ok(())
        };
        record(&mut expected, original.len())?;
        record(&mut actual, published.len())?;
    }
    compare(&actual, &expected);

    let tree = f.current()?.join("tree");
    let install = r#"
root=/tmp/corpus-root
mkdir -p "$root/etc/apk/keys"
cp "/repo/x86_64/$1" "$root/etc/apk/keys/"
native() {
    apk --root "$root" --arch x86_64 --repositories-file /dev/null \
        --no-network --repository /repo "$@"
}
native add --initdb --no-scripts
native update
# zstd-libs pulls in musl. The zstd CLI and py3-six have additional
# dependencies not in this offline corpus.
native add --no-scripts zstd-libs
for pkg in musl zstd-libs; do
    native info --installed "$pkg"
done
test -f "$root/usr/lib/libzstd.so.1"
"#;
    run(container("alpine", &tree).args(["sh", "-euc", install, "corpus-apk", key.key_name()]))?;
    f.close().await;
    Ok(())
}
