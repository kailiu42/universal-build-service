use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use sha2::{Digest as _, Sha256};
use ubs_cli_core::testing::{ScriptedServer, ScriptedStep};

use super::local_kvm_fixture::{
    DEB, DEB_CONFIG, DSC, SELECTED, artifacts, build, selected, steps, workspace,
};

#[tokio::test]
async fn rejects_ineligible_or_invalid_project_boot_inputs() -> Result<()> {
    let artifacts = artifacts(DEB)?;
    let [kernel, _, missing_initrd, wrong_arch, _] = artifacts.as_slice() else {
        panic!("unexpected Debian fixture contents");
    };
    for (packages, expected) in [
        (vec![(kernel, false)], "VMinstall: kernel-ubs"),
        (
            vec![(kernel, true), (missing_initrd, true)],
            "duplicate native dependency kernel-ubs",
        ),
        (vec![(missing_initrd, true)], "matching initrd"),
        (
            vec![(wrong_arch, true)],
            "requires a frozen version and native architecture amd64",
        ),
    ] {
        let mut script = steps(DEB_CONFIG, DSC, &packages);
        if packages
            .iter()
            .filter(|(package, _)| package.name == kernel.name)
            .count()
            > 1
        {
            // Duplicate identities are rejected before downloading either candidate.
            script.pop();
        }
        let server = ScriptedServer::start(script).await;
        let dir = workspace(&server, "pkg.dsc", DSC)?;
        let stderr = build(&dir, false).await?;
        server
            .verify()
            .unwrap_or_else(|error| panic!("{stderr}\n{error}"));
        assert!(
            stderr.contains(expected) && !stderr.contains(SELECTED),
            "{stderr}"
        );
        let offline = build(&dir, true).await?;
        assert!(offline.contains("trusted native lock"), "{offline}");
        server
            .verify()
            .expect("offline must not make an API request");
    }
    Ok(())
}

fn cached_entry(dir: &Path, name: &str) -> Result<Option<PathBuf>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if let Some(path) = cached_entry(&entry.path(), name)? {
                return Ok(Some(path));
            }
        } else if entry.file_name() == name {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

#[tokio::test]
async fn latest_kubernetes_policy_blocks_a_previously_trusted_local_build() -> Result<()> {
    let artifacts = artifacts(DEB)?;
    let [kernel, ..] = artifacts.as_slice() else {
        anyhow::bail!("missing Debian kernel fixture");
    };
    let mut script = steps(DEB_CONFIG, DSC, &[(kernel, true)]);
    script.extend([
        ScriptedStep::new("GET", "/build/P/standard/_buildconfig", 200, DEB_CONFIG),
        ScriptedStep::new(
            "GET",
            "/ubs/v1/projects/P/packages/pkg/build-isolation",
            200,
            r#"{"execution_provider":"k8s-kata"}"#,
        ),
    ]);
    let server = ScriptedServer::start(script).await;
    let dir = workspace(&server, "pkg.dsc", DSC)?;
    selected(&build(&dir, false).await?)?;
    selected(&build(&dir, true).await?)?;
    for offline in [false, true] {
        let stderr = build(&dir, offline).await?;
        assert!(
            stderr.contains("k8s-kata")
                && stderr.contains("ubsc rebuild")
                && !stderr.contains(SELECTED),
            "{stderr}"
        );
    }
    server
        .verify()
        .expect("Kubernetes policy must not request local inputs");
    Ok(())
}

#[tokio::test]
async fn offline_rejects_stale_or_changed_kernel_objects() -> Result<()> {
    const MAGIC: &[u8] = b"OSCNATIVE\0\x03";
    let artifacts = artifacts(DEB)?;
    let [kernel, _, _, _, agent_without_protocol] = artifacts.as_slice() else {
        panic!("unexpected Debian fixture contents");
    };
    // A selected agent package without a protocol member is still a normal
    // VMinstall dependency. It must not be read for boot agent selection.
    let server = ScriptedServer::start(steps(
        DEB_CONFIG,
        DSC,
        &[(kernel, true), (agent_without_protocol, true)],
    ))
    .await;
    let dir = workspace(&server, "pkg.dsc", DSC)?;
    let online = build(&dir, false).await?;
    server
        .verify()
        .unwrap_or_else(|error| panic!("{online}\n{error}"));
    selected(&online)?;

    let digest: [u8; 32] = Sha256::digest(&kernel.bytes).into();
    let cache = dir.path().join("cache");
    let lock = cached_entry(&cache, "snapshot")?.context("KVM must publish a trusted snapshot")?;
    let original = fs::read(&lock)?;
    let data = original
        .strip_prefix(MAGIC)
        .and_then(|bytes| bytes.get(32..))
        .context("expected the current native input lock format")?;
    let mut snapshot: serde_json::Value = serde_json::from_slice(data)?;
    let fields = snapshot.as_object().context("native input lock map")?;
    assert_eq!(
        fields["boot_kernel_object_sha256"],
        serde_json::json!(digest)
    );
    let packages = fields["packages"]
        .as_array()
        .context("native dependency pins")?;
    let agent_pin = packages
        .iter()
        .find(|package| package["name"] == agent_without_protocol.name)
        .context("explicit VMinstall agent must still be pinned")?;
    assert_eq!(agent_pin["vminstall"], serde_json::Value::Bool(true));
    assert!(!fields.keys().any(|key| key.contains("agent")));

    for (pinned, expected) in [
        (
            None,
            "native KVM input lock has no kernel-ubs object digest",
        ),
        (
            Some([0_u8; 32]),
            "selected KVM kernel-ubs object differs from the trusted lock",
        ),
    ] {
        let fields = snapshot.as_object_mut().context("native input lock map")?;
        if let Some(pinned) = pinned {
            fields.insert(
                "boot_kernel_object_sha256".into(),
                serde_json::to_value(pinned)?,
            );
        } else {
            fields.remove("boot_kernel_object_sha256");
        }
        let data = serde_json::to_vec(&snapshot)?;
        let digest = Sha256::digest(&data);
        fs::write(&lock, [MAGIC, &digest[..], data.as_slice()].concat())?;
        let stderr = build(&dir, true).await?;
        assert!(
            stderr.contains(expected) && !stderr.contains(SELECTED),
            "{stderr}"
        );
    }
    fs::write(&lock, original)?;

    let object = cached_entry(&cache, &hex::encode(digest))?
        .context("kernel must be staged as a pinned native object")?;
    let mut corrupted = kernel.bytes.clone();
    corrupted[0] ^= 1;
    fs::write(object, corrupted)?;
    let stderr = build(&dir, true).await?;
    for expected in [kernel.filename, "SHA-256 mismatch", "--offline"] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(!stderr.contains(SELECTED), "{stderr}");
    server
        .verify()
        .expect("offline builds may not contact the API");
    Ok(())
}
