//! APK v2 artifacts stay private until the winning signing lease settles.

use flate2::bufread::GzDecoder;
use ubs_db::build::binaries::BinaryKind;
use ubs_db::sign::SignedFormat;
use ubs_model::xml::{self, BuildInfo};
use ubs_storage_client::sign::apk::ApkPublicKey;

use super::*;

const APK_NAME: &str = "alpine-keys-2.5-r0.apk";
const RESULT_NAME: &str = "APKS/alpine-keys-2.5-r0.apk";
// Official Alpine v3.22 main/x86_64, MIT; verified by apk before pinning.
// SHA-256: 1069fa68769607690e46b0d689f1ad9b5e346be2752ece313685b4f29ec70e25.
pub(super) const APK: &[u8] = include_bytes!("../data/alpine-keys-2.5-r0.apk");
pub(super) const CONFIG: &str = "Type: apk\nBinarytype: apk\nRepotype: apk\n";

pub(super) fn buildinfo(config: &str) -> Result<String> {
    let mut info = BuildInfo::default();
    info.config = Some(config.into());
    Ok(xml::to_string(&info)?)
}

#[tokio::test]
async fn apk_winner_survives_crash_at_import_commit() -> Result<()> {
    signing_race(false).await
}

#[tokio::test]
#[ignore = "requires Docker with Alpine 3.22 and host openssl"]
async fn apk_and_openssl_verify_the_same_winning_bytes() -> Result<()> {
    signing_race(true).await
}

#[tokio::test]
async fn apk_config_must_explicitly_authorize_the_format() -> Result<()> {
    let fixture = Fixture::start().await?;
    let signer = TestSigner::new().await?;
    let queue = PgSignTaskQueue::new(fixture.db());
    for (config, name, diagnostic) in [
        (
            "Type: apk\nBinarytype: apk\n",
            RESULT_NAME,
            "requires explicit Repotype: apk",
        ),
        (CONFIG, "renamed.rpm", "an APK job must submit APK packages"),
    ] {
        commit_with_buildinfo(&fixture, &[(name, APK)], &buildinfo(config)?).await?;
        let claim = claim_one(&fixture, &queue).await?;
        let error = steps::write_apk_outputs(&fixture.store, &claim, &signer.client())
            .await
            .expect_err("signed a result for the wrong repository policy");
        assert!(
            matches!(error, steps::StepError::Permanent(ref message) if message.contains(diagnostic)),
            "{error}"
        );
        steps::fail(&queue, &claim, diagnostic).await?;
    }
    fixture.close().await;
    Ok(())
}

async fn signing_race(native_verifiers: bool) -> Result<()> {
    let fixture = Fixture::start().await?;
    let signer = TestSigner::new().await?;
    let replica = TestSigner::new().await?;
    import::install_key(&fixture, &signer).await?;
    let client = signer.client();
    let lease = commit_with_buildinfo(&fixture, &[(RESULT_NAME, APK)], &buildinfo(CONFIG)?).await?;
    let sealed = fixture
        .dir
        .path()
        .join(RepoLayout::job_file(lease.job.id, lease.job.attempt, RESULT_NAME)?.as_str());
    let queue = PgSignTaskQueue::new(fixture.db());
    let abandoned = claim_one(&fixture, &queue).await?;
    let orphan = steps::write_apk_outputs(&fixture.store, &abandoned, &client)
        .await?
        .context("first attempt wrote the package before crashing")?;
    assert!(!importer::import_package(&fixture.store.state).await?);

    let winner = reclaim(&fixture, &queue, &abandoned).await?;
    assert!(matches!(
        steps::complete_with_outputs(&queue, &abandoned, &orphan).await,
        Err(SignTaskError::LeaseLost(_))
    ));
    let written = steps::write_apk_outputs(&fixture.store, &winner, &replica.client())
        .await?
        .context("replica did not write a replacement")?;
    assert_eq!(written.manifest().format, SignedFormat::Apk);
    assert_eq!(written.manifest().files, orphan.manifest().files);
    assert_eq!(std::fs::read(&sealed)?, APK);

    let private = |claim: &Claim<SignTask>| -> Result<PathBuf> {
        Ok(fixture.dir.path().join(
            RepoLayout::signed_file(
                lease.job.id,
                lease.job.attempt,
                claim.attempt.number(),
                RESULT_NAME,
            )?
            .as_str(),
        ))
    };
    let expected = std::fs::read(private(&winner)?)?;
    assert_eq!(std::fs::read(private(&abandoned)?)?, expected);
    assert_ne!(expected, APK);
    std::fs::write(private(&abandoned)?, b"discarded attempt")?;
    assert_eq!(
        steps::complete_with_outputs(&queue, &winner, &written).await?,
        SignCompletion::Succeeded,
    );
    importer::interrupt_import(&fixture.store.state, importer::CrashPoint::PgCommitted).await?;
    importer::recover(&fixture.store.state).await?;
    assert_eq!(fixture.state(lease).await?, BuildJobState::Done);
    assert!(!importer::import_package(&fixture.store.state).await?);
    let mut conn = fixture.db().pool().acquire().await?;
    let files = PgBinaries
        .list_package(&mut conn, &fixture.target, &fixture.package.clone().into())
        .await?;
    let [package] = files.as_slice() else {
        anyhow::bail!("expected only the winning APK: {files:?}");
    };
    assert!(matches!(package.file.kind, BinaryKind::Package(_)));
    assert_eq!(package.file.filename.as_str(), APK_NAME);
    assert_eq!(package.file.sha256, written.manifest().files[0].sha256);
    assert_eq!(package.file.size, written.manifest().files[0].size);
    let full = PgBinaries.list_full(&mut conn, &fixture.target).await?;
    assert_eq!(
        full.iter().map(|entry| entry.binary.id).collect::<Vec<_>>(),
        [package.id]
    );
    drop(conn);
    let result = fixture
        .download(&format!("{REPO_URL}/{PACKAGE}/{APK_NAME}"))
        .await;
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(bytes(result).await, expected);

    let (signature_tar, control_and_data) = split(&expected)?;
    let (_, original_payload) = split(APK)?;
    assert_eq!(control_and_data, original_payload);
    if native_verifiers {
        let key = client.prepare(PROJECT, SignatureType::Binary, None).await?;
        let key = ApkPublicKey::from_armored(key.armored_public_key(), key.fingerprint())?;
        cross_verify(&key, APK_NAME, &expected, &signature_tar, control_and_data)?;
    }
    fixture.close().await;
    Ok(())
}

pub(super) fn split(input: &[u8]) -> Result<(Vec<u8>, &[u8])> {
    let mut gzip = GzDecoder::new(input);
    let mut member = Vec::new();
    gzip.read_to_end(&mut member)?;
    Ok((member, gzip.into_inner()))
}

pub(super) fn cross_verify(
    key: &ApkPublicKey,
    name: &str,
    signed: &[u8],
    signature_tar: &[u8],
    payload: &[u8],
) -> Result<()> {
    use std::{fs, process::Command};

    use super::corpus::{check_command, run_command};

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("keys"))?;
    fs::create_dir(root.join("wrong-keys"))?;
    let public_key = root.join("keys").join(key.key_name());
    let pem = key.to_pem()?;
    fs::write(&public_key, &pem)?;
    fs::write(root.join("wrong-keys/unrelated.rsa.pub"), &pem)?;
    fs::write(root.join(name), signed)?;
    let (_, data) = split(payload)?;
    anyhow::ensure!(data.len() >= 8, "signed APK has no data gzip member");
    let control_size = payload.len() - data.len();
    fs::write(root.join("control.gz"), &payload[..control_size])?;
    // POSIX tar size field; read the actual on-disk RSA signature with no UBS decoder.
    let size = signature_tar
        .get(124..136)
        .context("truncated signature tar header")?;
    let size = std::str::from_utf8(size)?.trim_matches([' ', '\0']);
    let size = usize::from_str_radix(size, 8)?;
    let rsa = signature_tar
        .get(512..512usize.saturating_add(size))
        .filter(|rsa| !rsa.is_empty())
        .context("missing RSA signature in the signature tar")?;
    fs::write(root.join("signature"), rsa)?;
    let verify_rsa = |signature: &str| {
        run_command(
            Command::new("openssl")
                .current_dir(root)
                .args(["dgst", "-sha256", "-verify"])
                .arg(&public_key)
                .args(["-signature", signature, "control.gz"]),
        )
    };
    check_command(
        verify_rsa("signature")?,
        "OpenSSL rejected the APK signature",
    )?;
    let mut wrong_rsa = rsa.to_vec();
    wrong_rsa[0] ^= 1;
    fs::write(root.join("wrong-rsa"), &wrong_rsa)?;
    assert_eq!(
        verify_rsa("wrong-rsa")?.status.code(),
        Some(1),
        "OpenSSL did not reject the corrupt APK signature"
    );
    fs::write(
        root.join("wrong-rsa.apk"),
        [key.signature_member(&wrong_rsa)?.as_slice(), payload].concat(),
    )?;
    let sig_size = signed.len() - payload.len();
    let mut tampered = signed.to_vec();
    for (name, offset) in [
        ("tampered-signature.apk", sig_size - 8),
        ("tampered-control.apk", sig_size + control_size - 8),
        ("tampered-data.apk", signed.len() - 8),
    ] {
        tampered[offset] ^= 1;
        fs::write(root.join(name), &tampered)?;
        tampered[offset] ^= 1;
    }
    let verify = r#"
verify() {
    apk --repositories-file /dev/null --no-network --no-cache \
        --keys-dir "/fixture/$1" verify "/fixture/$2"
}
reject() {
    if verify "$@"; then
        echo "apk accepted $2 with keys from $1" >&2
        exit 1
    fi
}
verify keys "$1"
for file in wrong-rsa.apk tampered-signature.apk tampered-control.apk tampered-data.apk; do
    reject keys "$file"
done
reject wrong-keys "$1"
"#;
    check_command(
        run_command(
            Command::new("docker")
                .args(["run", "--rm", "--pull=never", "--network", "none", "-v"])
                .arg(format!("{}:/fixture:ro", root.display()))
                .args([
                    binary_corpus::image("alpine"),
                    "/bin/sh",
                    "-ec",
                    verify,
                    "verify-apk",
                    name,
                ]),
        )?,
        "native APK signature verification",
    )?;
    Ok(())
}
