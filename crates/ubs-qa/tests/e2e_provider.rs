//! Replay the evidence from the opt-in RFC-0011 provider scenarios.

use std::{collections::BTreeMap, fs, io, path::Path};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

#[path = "../src/checksum.rs"]
mod checksum;

#[derive(Debug, Deserialize)]
struct Run {
    #[serde(flatten)]
    identity: Attempt,
    input_sha256: String,
    cache_domain: String,
    artifact_sha256: String,
}

#[derive(Debug, Deserialize)]
struct Attempt {
    job_id: u64,
    attempt: u32,
    workspace: String,
}

#[derive(Deserialize)]
struct Job {
    name: String,
    uid: String,
}

#[derive(Deserialize)]
struct Pod {
    uid: String,
    job_uid: String,
}

#[derive(Deserialize)]
struct Kubernetes {
    job: Job,
    pod: Pod,
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn check_pair(cold: &Run, warm: &Run) -> Result<()> {
    ensure!(
        (cold.identity.job_id, cold.identity.attempt)
            != (warm.identity.job_id, warm.identity.attempt),
        "cold and warm evidence describe the same job/attempt"
    );
    ensure!(
        is_sha256(&cold.input_sha256) && cold.input_sha256 == warm.input_sha256,
        "cold and warm frozen inputs differ"
    );
    ensure!(
        !cold.cache_domain.is_empty() && cold.cache_domain == warm.cache_domain,
        "cold and warm runs did not share a cache domain"
    );
    ensure!(
        cold.identity.workspace != warm.identity.workspace,
        "cold and warm runs need independent workspaces"
    );
    Ok(())
}

fn check_kubernetes(attempt: &Attempt, captured: &Kubernetes) -> Result<()> {
    ensure!(
        attempt.job_id > 0
            && attempt.attempt > 0
            && captured.job.name == format!("ubsb-{:x}-{:x}", attempt.job_id, attempt.attempt),
        "Kubernetes Job belongs to a different job/attempt"
    );
    ensure!(
        !captured.job.uid.is_empty() && captured.job.uid == captured.pod.job_uid,
        "Kubernetes Job does not own the captured Pod"
    );
    ensure!(
        !captured.pod.uid.is_empty() && captured.pod.uid == attempt.workspace,
        "Kubernetes Pod does not own the captured workspace"
    );
    Ok(())
}

fn verify_artifact(expected: &str, mut artifact: impl io::Read) -> Result<()> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    let mut saw_content = false;
    loop {
        let n = artifact.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        saw_content = true;
        hash.update(&buffer[..n]);
    }
    ensure!(saw_content, "published artifact is empty");
    ensure!(
        checksum::lowercase_hex(&hash.finalize()) == expected,
        "downloaded artifact differs from published SHA-256"
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum CacheRun {
    Cold,
    Warm,
}

fn check_sstate(log: &str, run: CacheRun) -> Result<()> {
    let summary = log
        .lines()
        .rev()
        .find_map(|line| {
            let line = line.trim();
            line.strip_prefix("Sstate summary: ")
                .or_else(|| line.strip_prefix("NOTE: Sstate summary: "))
        })
        .context("missing BitBake sstate summary")?;
    let mut fields = summary.split_whitespace();
    let mut count = |field: &str| -> Result<u64> {
        ensure!(fields.next() == Some(field), "missing sstate field {field}");
        Ok(fields.next().context("missing sstate count")?.parse()?)
    };
    let wanted = count("Wanted")?;
    let local = count("Local")?;
    let mirrors = count("Mirrors")?;
    let missed = count("Missed")?;
    ensure!(
        wanted > 0 && local == 0 && mirrors.checked_add(missed) == Some(wanted),
        "invalid sstate counts for a fresh workspace: {summary}"
    );
    let restored = log.lines().any(|line| {
        line.trim_start().starts_with("NOTE: recipe ")
            && line.trim_end().ends_with("_setscene: Succeeded")
    });
    match run {
        CacheRun::Cold => ensure!(mirrors == 0 && !restored, "cold run restored sstate"),
        CacheRun::Warm => ensure!(
            mirrors > 0 && restored,
            "warm run has no successful mirror-backed setscene restore"
        ),
    }
    Ok(())
}

fn check_no_publication(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Result<()> {
    ensure!(
        before
            .iter()
            .chain(after)
            .all(|(name, digest)| !name.is_empty() && is_sha256(digest)),
        "invalid publication inventory"
    );
    ensure!(before == after, "cancelled job changed published artifacts");
    Ok(())
}

#[test]
#[ignore = "requires actual cold/warm Kubernetes Yocto evidence"]
fn live_yocto() -> Result<()> {
    let root = std::env::var_os("UBS_QA_PROVIDER_REPLAY").context("set UBS_QA_PROVIDER_REPLAY")?;
    let yocto = Path::new(&root).join("yocto");
    let cold = yocto.join("cold");
    let warm = yocto.join("warm");
    let cold_run = read_json(&cold.join("run.json"))?;
    let warm_run = read_json(&warm.join("run.json"))?;
    check_pair(&cold_run, &warm_run)?;
    for (dir, run, cache) in [
        (cold, cold_run, CacheRun::Cold),
        (warm, warm_run, CacheRun::Warm),
    ] {
        check_kubernetes(&run.identity, &read_json(&dir.join("k8s.json"))?)
            .with_context(|| format!("replay {}", dir.display()))?;
        let log = fs::read_to_string(dir.join("build.log"))?;
        check_sstate(&log, cache).with_context(|| format!("replay {}", dir.display()))?;
        verify_artifact(&run.artifact_sha256, fs::File::open(dir.join("artifact"))?)
            .with_context(|| format!("replay {}", dir.display()))?;
    }
    Ok(())
}

#[test]
#[ignore = "requires actual cancellation evidence"]
fn live_cancel() -> Result<()> {
    let root = std::env::var_os("UBS_QA_PROVIDER_REPLAY").context("set UBS_QA_PROVIDER_REPLAY")?;
    let cancel = Path::new(&root).join("cancel");
    check_kubernetes(
        &read_json(&cancel.join("run.json"))?,
        &read_json(&cancel.join("k8s.json"))?,
    )?;
    check_no_publication(
        &read_json(&cancel.join("before.json"))?,
        &read_json(&cancel.join("after.json"))?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const COLD: &str = "Sstate summary: Wanted 3 Local 0 Mirrors 0 Missed 3 Current 0";
    const WARM: &str = "Sstate summary: Wanted 3 Local 0 Mirrors 2 Missed 1 Current 0";
    const RESTORE: &str = "NOTE: recipe hello-1.0-r0: task do_package_setscene: Succeeded";

    fn run(job_id: u64, workspace: &str) -> Run {
        Run {
            identity: Attempt {
                job_id,
                attempt: 1,
                workspace: workspace.into(),
            },
            input_sha256: DIGEST.into(),
            cache_domain: "test-domain".into(),
            artifact_sha256: DIGEST.into(),
        }
    }

    #[test]
    fn rejects_replayed_attempt_even_with_a_different_workspace() -> Result<()> {
        let cold = run(44, "pod-cold");
        check_pair(&cold, &run(45, "pod-warm"))?;
        let error = check_pair(&cold, &run(44, "pod-warm")).expect_err("repeated job and attempt");
        assert!(error.to_string().contains("same job/attempt"));
        Ok(())
    }

    #[test]
    fn rejects_a_job_capture_from_a_different_attempt() -> Result<()> {
        let run = run(44, "pod-cold");
        let mut captured = Kubernetes {
            job: Job {
                name: "ubsb-2c-1".into(),
                uid: "job-cold".into(),
            },
            pod: Pod {
                uid: "pod-cold".into(),
                job_uid: "job-cold".into(),
            },
        };
        check_kubernetes(&run.identity, &captured)?;
        captured.job.name = "ubsb-2c-2".into();
        let error =
            check_kubernetes(&run.identity, &captured).expect_err("Job from attempt number 2");
        assert!(error.to_string().contains("different job/attempt"));
        Ok(())
    }

    #[test]
    fn published_digest_is_checked_against_artifact_content() -> Result<()> {
        let data = "hello";
        let digest = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        verify_artifact(digest, data.as_bytes())?;
        assert!(verify_artifact(digest, "HELLO".as_bytes()).is_err());
        assert!(verify_artifact(DIGEST, io::empty()).is_err());
        Ok(())
    }

    #[test]
    fn mirror_availability_or_elapsed_time_does_not_prove_a_restore() -> Result<()> {
        check_sstate(COLD, CacheRun::Cold)?;
        check_sstate(&format!("{WARM}\n{RESTORE}"), CacheRun::Warm)?;
        assert!(check_sstate(WARM, CacheRun::Warm).is_err());
        assert!(check_sstate("completed in 0.1s", CacheRun::Warm).is_err());
        assert!(check_sstate(&format!("{COLD}\n{RESTORE}"), CacheRun::Warm).is_err());
        assert!(check_sstate(&format!("{WARM}\n{RESTORE}"), CacheRun::Cold).is_err());
        Ok(())
    }

    #[test]
    fn cancellation_rejects_new_or_replaced_publication() -> Result<()> {
        let before = BTreeMap::from([("hello.rpm".into(), DIGEST.into())]);
        check_no_publication(&before, &before)?;
        let new = BTreeMap::from([("after.rpm".into(), DIGEST.into())]);
        let replaced = BTreeMap::from([("hello.rpm".into(), "f".repeat(64))]);
        assert!(check_no_publication(&before, &new).is_err());
        assert!(check_no_publication(&before, &replaced).is_err());
        Ok(())
    }
}
