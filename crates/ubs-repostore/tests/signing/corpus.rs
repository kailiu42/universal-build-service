//! Real distribution packages cross the worker commit, signer, and importer boundary.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::ensure;
use pgp::ser::Serialize as _;
use ubs_db::build::binaries::{Binary, BinaryKind};
use ubs_solv::{BinRef, Pool};
use ubs_storage_client::sign::apk::ApkPublicKey;
use ubs_storage_client::sign::openpgp::{Detached, SigParams};

use super::binary_corpus::{self, Sample};
use super::*;
use crate::tests::{Bytes, capability, patch, to_bytes, upload_path};

#[tokio::test]
#[ignore = "requires PostgreSQL and digest-pinned Leap and Fedora images"]
async fn corpus_rpm_import_and_native_signatures() -> Result<()> {
    exercise("rpm", "<buildinfo/>", Some(verify_rpms)).await
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn corpus_debian_import_metadata() -> Result<()> {
    exercise("deb", "<buildinfo/>", None).await
}

#[tokio::test]
#[ignore = "requires PostgreSQL, tar with zstd support, and gpgv"]
async fn corpus_arch_import_and_native_signatures() -> Result<()> {
    exercise("arch", "<buildinfo/>", Some(verify_arch)).await
}

#[tokio::test]
#[ignore = "requires PostgreSQL, digest-pinned Alpine image, and openssl"]
async fn corpus_apk_import_and_native_signatures() -> Result<()> {
    exercise("apk", &apk::buildinfo(apk::CONFIG)?, Some(verify_apks)).await
}

struct Artifact {
    sample: Sample,
    name: String,
    original: Bytes,
    imported: Bytes,
    sidecar: Option<Bytes>,
}

type Verify = fn(&[Artifact], &Detached<SigParams>) -> Result<()>;

async fn exercise(format: &str, buildinfo: &str, verify: Option<Verify>) -> Result<()> {
    let mut artifacts = binary_corpus::samples()?
        .into_iter()
        .filter(|sample| sample.format == format)
        .map(|sample| {
            let name = sample
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .context("corpus path has no UTF-8 basename")?
                .to_owned();
            let original = fs::read(&sample.path)
                .with_context(|| format!("read {}", sample.path.display()))?;
            Ok(Artifact {
                sample,
                name,
                original: original.into(),
                imported: Bytes::new(),
                sidecar: None,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(!artifacts.is_empty(), "no {format} packages in the corpus");

    let fixture = Fixture::start().await?;
    let signer = if verify.is_some() {
        let signer = TestSigner::new().await?;
        import::install_key(&fixture, &signer).await?;
        Some(signer)
    } else {
        None
    };
    let lease = fixture
        .schedule_job(
            &format!("{VERIFY}  {PACKAGE}\n"),
            signer.is_some(),
            buildinfo,
        )
        .await?;
    let token = capability(lease, 0, 0);
    let mut files = Vec::with_capacity(artifacts.len());
    for artifact in &artifacts {
        let response = patch(
            &fixture.app,
            &upload_path(lease, &artifact.name),
            token.as_str(),
            "0",
            artifact.original.clone(),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::NO_CONTENT,
            "stage {}",
            artifact.name
        );
        files.push(commit_file(&artifact.name, &artifact.original));
    }
    commit_job(&fixture, lease, files).await?;
    if let Some(signer) = &signer {
        assert_eq!(fixture.state(lease).await?, BuildJobState::Signing);
        let queue = PgSignTaskQueue::new(fixture.db());
        let claim = claim_one(&fixture, &queue).await?;
        let task = claim.id;
        let attempt = claim.attempt.number();
        run_claim(
            &fixture.store,
            &queue,
            &signer.client(),
            claim,
            &CancellationToken::new(),
        )
        .await;
        assert_task(&fixture, task, ("succeeded", attempt, 0)).await?;
    }
    assert!(importer::import_package(&fixture.store.state).await?);
    assert_eq!(fixture.state(lease).await?, BuildJobState::Done);
    let binaries = {
        let mut conn = fixture.db().pool().acquire().await?;
        PgBinaries
            .list_package(&mut conn, &fixture.target, &fixture.package.clone().into())
            .await?
    };
    let arch = format == "arch";
    assert_eq!(binaries.len(), artifacts.len() * if arch { 2 } else { 1 });
    for artifact in &mut artifacts {
        let binary = find_binary(&binaries, &artifact.name)?;
        assert_eq!(binary.file.origin.job_id(), Some(lease.job.id));
        assert_metadata(binary, &artifact.sample, &artifact.name)?;
        artifact.imported = download(&fixture, binary).await?;
        if arch {
            let sidecar = find_binary(&binaries, &format!("{}.sig", artifact.name))?;
            assert_eq!(sidecar.file.origin.job_id(), Some(lease.job.id));
            assert_eq!(sidecar.file.kind, BinaryKind::Other);
            artifact.sidecar = Some(download(&fixture, sidecar).await?);
        }
        if arch || signer.is_none() {
            assert_eq!(binary.file.sha256.as_str(), artifact.sample.sha256);
            assert_eq!(artifact.imported, artifact.original, "{}", artifact.name);
        }
    }
    if let (Some(verify), Some(signer)) = (verify, signer) {
        let key = signer
            .client()
            .prepare(PROJECT, SignatureType::Binary, None)
            .await?;
        verify(&artifacts, &key)?;
    }
    fixture.close().await;
    Ok(())
}

fn find_binary<'a>(binaries: &'a [Binary], name: &str) -> Result<&'a Binary> {
    binaries
        .iter()
        .find(|binary| binary.file.filename.as_str() == name)
        .with_context(|| format!("missing {name} in PgBinaries"))
}

async fn download(fixture: &Fixture, binary: &Binary) -> Result<Bytes> {
    use sha2::{Digest as _, Sha256};

    let name = &binary.file.filename;
    let response = fixture
        .download(&format!("{REPO_URL}/{PACKAGE}/{name}"))
        .await;
    assert_eq!(response.status(), StatusCode::OK, "{name}");
    let downloaded = to_bytes(response.into_body(), binary.file.size.try_into()?).await?;
    assert_eq!(
        hex::encode(Sha256::digest(&downloaded)),
        binary.file.sha256.as_str(),
        "{name}"
    );
    Ok(downloaded)
}

fn assert_metadata(binary: &Binary, sample: &Sample, filename: &str) -> Result<()> {
    let debug = ["-debuginfo", "-debugsource", "-dbgsym", "-debug", "-dbg"]
        .into_iter()
        .any(|suffix| sample.name.ends_with(suffix));
    if debug {
        // Debug outputs are intentionally catalogued without installable package headers.
        // Check their metadata through the same header reader before that policy boundary.
        assert_eq!(binary.file.kind, BinaryKind::Other, "{filename}");
        let mut pool = Pool::new();
        let repo = pool.repo_from_bins(
            "debug-corpus",
            sample.path.parent().context("debug sample has no parent")?,
            &[BinRef {
                path: Path::new(filename),
                id: &sample.sha256,
            }],
        )?;
        let mut packages = pool.packages(repo);
        let pkg = pool
            .pkg(packages.next().context("debug package header missing")?)
            .context("invalid debug package header")?
            .data();
        assert!(packages.next().is_none(), "extra header for {filename}");
        let epoch = pkg.epoch.as_deref().unwrap_or("0").parse()?;
        assert_identity(
            (
                &pkg.name,
                epoch,
                &pkg.version,
                pkg.release.as_deref().unwrap_or_default(),
                &pkg.arch,
                pkg.source.as_deref(),
            ),
            sample,
            filename,
        );
    } else {
        let BinaryKind::Package(pkg) = &binary.file.kind else {
            anyhow::bail!("{filename} has no package metadata in PgBinaries");
        };
        assert_identity(
            (
                &pkg.name,
                u64::from(pkg.epoch),
                &pkg.version,
                &pkg.release,
                pkg.arch.as_str(),
                pkg.deps.source.as_deref(),
            ),
            sample,
            filename,
        );
    }
    Ok(())
}

fn assert_identity(
    (name, epoch, version, release, arch, source): (&str, u64, &str, &str, &str, Option<&str>),
    sample: &Sample,
    filename: &str,
) {
    assert_eq!(
        (name, epoch, version, release, arch),
        (
            sample.name.as_str(),
            sample.epoch,
            sample.version.as_str(),
            sample.release.as_str(),
            sample.arch.as_str(),
        ),
        "{filename}"
    );
    // libsolv's native Arch importer does not currently read pkgbase. For Arch,
    // check pkgbase independently against the native .PKGINFO in verify_arch.
    if sample.format != "arch" || source.is_some() {
        assert_eq!(source.unwrap_or_default(), sample.source, "{filename}");
    }
}

fn verify_rpms(artifacts: &[Artifact], key: &Detached<SigParams>) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(root.join("project.asc"), key.armored_public_key())?;
    fs::create_dir(root.join("signed"))?;
    fs::create_dir(root.join("tampered"))?;
    for artifact in artifacts {
        let mut original = artifact.original.as_ref();
        let old = PackageMetadata::parse(&mut original)?;
        ensure!(
            !old.raw_signatures()?.is_empty(),
            "{} does not have an upstream RPM signature",
            artifact.name
        );
        let mut payload = artifact.imported.as_ref();
        let signed = PackageMetadata::parse(&mut payload)?;
        assert_eq!(signed.raw_signatures()?.len(), 1, "{}", artifact.name);
        assert_ne!(artifact.imported, artifact.original, "{}", artifact.name);
        assert_eq!(payload, original, "RPM payload changed: {}", artifact.name);
        let payload_start = artifact.imported.len() - payload.len();
        let original_start = artifact.original.len() - original.len();
        assert_eq!(
            artifact.imported[signed.get_package_segment_offsets().header as usize..payload_start],
            artifact.original[old.get_package_segment_offsets().header as usize..original_start],
            "RPM main header changed: {}",
            artifact.name
        );
        fs::write(root.join("signed").join(&artifact.name), &artifact.imported)?;
        let mut tampered = artifact.imported.to_vec();
        ensure!(!payload.is_empty(), "empty RPM payload: {}", artifact.name);
        tampered[payload_start + payload.len() / 2] ^= 1;
        fs::write(root.join("tampered").join(&artifact.name), tampered)?;
    }
    let images = include_str!("../../../../.github/test-images.txt");
    for repository in [
        "registry.opensuse.org/opensuse/leap:",
        "registry.fedoraproject.org/fedora:",
    ] {
        let image = images
            .lines()
            .find(|line| line.starts_with(repository))
            .with_context(|| format!("{repository} missing from test-images.txt"))?;
        check_command(
            run_command(
                Command::new("docker")
                    .args(["run", "--rm", "--pull=never", "--network", "none", "-v"])
                    .arg(format!("{}:/fixture:ro", root.display()))
                    .args([
                        "--entrypoint",
                        "/bin/sh",
                        image,
                        "-ec",
                        r#"
export LC_ALL=C
db=$(mktemp -d)
rpmkeys --dbpath "$db" --import /fixture/project.asc
for file in /fixture/signed/*.rpm; do
    output=$(rpmkeys --dbpath "$db" --checksig --verbose "$file") || {
        printf '%s\n' "$output"; exit 1;
    }
    printf '%s\n' "$output"
    printf '%s\n' "$output" | grep -Eiq 'signature.*: OK'
    if rpmkeys --dbpath "$db" --checksig "/fixture/tampered/${file##*/}"; then
        echo "rpmkeys accepted a tampered payload: $file" >&2
        exit 1
    fi
done
"#,
                    ]),
            )?,
            image,
        )?;
    }
    Ok(())
}

fn verify_arch(artifacts: &[Artifact], key: &Detached<SigParams>) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let keyring = root.join("project.gpg");
    fs::write(&keyring, key.public_key().to_bytes()?)?;
    for artifact in artifacts {
        let info = check_command(
            run_command(
                Command::new("tar")
                    .arg("-xOf")
                    .arg(&artifact.sample.path)
                    .arg(".PKGINFO"),
            )?,
            &artifact.name,
        )?;
        let info = std::str::from_utf8(&info.stdout)?;
        let pkgbase = info
            .lines()
            .find_map(|line| line.strip_prefix("pkgbase = "))
            .context("missing pkgbase in Arch .PKGINFO")?;
        assert_eq!(pkgbase, artifact.sample.source, "{}", artifact.name);

        let signature = root.join("package.sig");
        fs::write(
            &signature,
            artifact
                .sidecar
                .as_ref()
                .context("missing Arch signature")?,
        )?;
        let verify = |package: &Path| {
            run_command(
                Command::new("gpgv")
                    .arg("--homedir")
                    .arg(root)
                    .arg("--keyring")
                    .arg(&keyring)
                    .arg(&signature)
                    .arg(package),
            )
        };
        // The downloaded bytes already matched the corpus file exactly.
        check_command(verify(&artifact.sample.path)?, &artifact.name)?;
        let mut tampered = artifact.imported.to_vec();
        let middle = tampered.len() / 2;
        tampered[middle] ^= 1;
        let bad = root.join("tampered.pkg.tar.zst");
        fs::write(&bad, tampered)?;
        let rejected = verify(&bad)?;
        ensure!(
            rejected.status.code() == Some(1),
            "gpgv did not reject the tampered {}: {}",
            artifact.name,
            String::from_utf8_lossy(&rejected.stderr)
        );
    }
    Ok(())
}

fn verify_apks(artifacts: &[Artifact], key: &Detached<SigParams>) -> Result<()> {
    let key = ApkPublicKey::from_armored(key.armored_public_key(), key.fingerprint())?;
    for artifact in artifacts {
        let (signature, payload) = apk::split(&artifact.imported)?;
        let (_, original_payload) = apk::split(&artifact.original)?;
        assert_ne!(artifact.imported, artifact.original, "{}", artifact.name);
        assert_eq!(payload, original_payload, "{}", artifact.name);
        apk::cross_verify(
            &key,
            &artifact.name,
            &artifact.imported,
            &signature,
            payload,
        )
        .with_context(|| format!("verify {}", artifact.name))?;
    }
    Ok(())
}

pub(super) fn run_command(command: &mut Command) -> Result<Output> {
    command
        .output()
        .with_context(|| format!("execute {command:?}"))
}

pub(super) fn check_command(output: Output, description: &str) -> Result<Output> {
    ensure!(
        output.status.success(),
        "{description}: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}
