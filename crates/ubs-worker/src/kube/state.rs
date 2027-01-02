//! The controller's private PVC is authoritative for resume. It never stores tickets.
//! Lease rotation leaves the immutable assignment and selection intact.

use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use prost::Message as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ubs_proto::worker::v1::{AssignJob, ResourceTelemetry};

use super::{INTENT, name, uid};

const ASSIGNMENT: &str = "assignment.pb";
const LEASE: &str = "lease";
const PROGRESS: &str = "progress.json";
const JOB_IDENTITY: &str = "job-identity.json";
pub(super) const RESULT: &str = "result.pb";
pub(super) const REJECT: &str = "rejected";
pub(super) const DISCARD: &str = "discarded";
pub(super) const QUARANTINE: &str = "quarantined";

/// The creation intent recognizes a Job after a lost API response. Once its
/// UID is recorded, that annotation alone is never sufficient to adopt it.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JobIdentity {
    pub(super) name: String,
    pub(super) intent: String,
    pub(super) uid: Option<String>,
    pub(super) pod_uid: Option<String>,
    pub(super) removed: bool,
}

impl JobIdentity {
    pub(super) fn begin(root: &Path, expected: &str) -> Result<Self> {
        if let Some(identity) = Self::load(root)? {
            ensure!(identity.name == expected, "Kubernetes Job name changed");
            return Ok(identity);
        }
        let mut file = tempfile::Builder::new().rand_bytes(32).tempfile_in(root)?;
        let identity = Self {
            name: expected.to_owned(),
            intent: file
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .context("missing Kubernetes creation intent ID")?
                .to_owned(),
            uid: None,
            pod_uid: None,
            removed: false,
        };
        serde_json::to_writer(&mut file, &identity)?;
        sync_and_persist(root, JOB_IDENTITY, file)?;
        Ok(identity)
    }

    pub(super) fn load(root: &Path) -> Result<Option<Self>> {
        read_optional(root, JOB_IDENTITY)?
            .map(|bytes| serde_json::from_slice(&bytes).context("decoding Kubernetes Job identity"))
            .transpose()
    }

    pub(super) fn check(&self, object: &Value) -> Result<()> {
        let actual_uid = uid(object)?;
        ensure!(
            !self.removed
                && name(object)? == self.name
                && object["metadata"]["annotations"][INTENT].as_str() == Some(self.intent.as_str())
                && self
                    .uid
                    .as_deref()
                    .is_none_or(|expected| expected == actual_uid),
            "Kubernetes Job does not match its durable identity"
        );
        Ok(())
    }

    pub(super) fn record_uid(&mut self, root: &Path, object: &Value) -> Result<()> {
        self.check(object)?;
        if self.uid.is_none() {
            self.uid = Some(uid(object)?.to_owned());
            self.save(root)?;
        }
        Ok(())
    }

    pub(super) fn record_pod_uid(&mut self, root: &Path, pod: &Value) -> Result<()> {
        let actual = uid(pod)?;
        match &self.pod_uid {
            Some(expected) => ensure!(actual == expected, "Kubernetes Pod identity changed"),
            None => {
                self.pod_uid = Some(actual.to_owned());
                self.save(root)?;
            }
        }
        Ok(())
    }

    pub(super) fn save(&self, root: &Path) -> Result<()> {
        atomic(root, JOB_IDENTITY, &serde_json::to_vec(self)?)
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Progress {
    pub(super) started: bool,
    pub(super) transfer_started: bool,
    pub(super) wait_since: Option<u64>,
    pub(super) pull_since: Option<u64>,
    pub(super) deadline: u64,
    pub(super) began: u64,
    pub(super) last_log: u64,
    pub(super) source_offset: u64,
    pub(super) log_bytes: u64,
    #[serde(default)]
    pub(super) log_finalized: bool,
    #[serde(default)]
    pub(super) package_log_phases: u8,
    pub(super) sample_seq: Option<u64>,
    sample: Vec<u8>,
}

impl Progress {
    pub(super) fn load(root: &Path) -> Result<Self> {
        match fs::read(root.join(PROGRESS)) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("decoding Kubernetes job state"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn save(&self, root: &Path) -> Result<()> {
        atomic(root, PROGRESS, &serde_json::to_vec(self)?)
    }

    pub(super) fn sample(&self) -> Option<ResourceTelemetry> {
        (!self.sample.is_empty())
            .then(|| ResourceTelemetry::decode(self.sample.as_slice()).ok())
            .flatten()
    }

    pub(super) fn record_sample(&mut self, seq: u64, sample: &ResourceTelemetry) {
        if self.sample_seq.is_none_or(|previous| seq > previous) {
            self.sample_seq = Some(seq);
            self.sample = sample.encode_to_vec();
        }
    }
}

pub(super) fn terminal(root: &Path) -> io::Result<bool> {
    Ok(root.join(RESULT).try_exists()? || root.join(REJECT).try_exists()?)
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn atomic(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    file.write_all(bytes)?;
    sync_and_persist(root, name, file)
}

fn sync_and_persist(root: &Path, name: &str, file: tempfile::NamedTempFile) -> Result<()> {
    file.as_file().sync_all()?;
    file.persist(root.join(name)).map_err(|error| error.error)?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

pub(super) fn lease(root: &Path, lease_id: u64) -> Result<()> {
    atomic(root, LEASE, &lease_id.to_le_bytes())
}

pub(super) fn load_assignment(root: &Path) -> Result<AssignJob> {
    let mut assign = AssignJob::decode(fs::read(root.join(ASSIGNMENT))?.as_slice())?;
    ensure!(
        assign.capability_token.is_empty(),
        "unexpected credential in controller state"
    );
    if let Some(raw) = read_optional(root, LEASE)? {
        assign.lease_id = u64::from_le_bytes(raw.as_slice().try_into()?);
    }
    Ok(assign)
}

pub(super) fn read_optional(root: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    match fs::read(root.join(name)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn initialize(root: &Path, assign: &AssignJob) -> Result<()> {
    ensure!(
        assign.capability_token.is_empty(),
        "refusing to persist a Kubernetes job ticket"
    );
    let parent = root.parent().context("missing Kubernetes state base")?;
    let dir = tempfile::Builder::new()
        .prefix(".pending-")
        .tempdir_in(parent)?;
    fs::File::create_new(dir.path().join(".build.log"))?.sync_all()?;
    if assign.yocto_task.is_none() {
        fs::File::create_new(dir.path().join(".build.meta"))?.sync_all()?;
    }
    atomic(dir.path(), ASSIGNMENT, &assign.encode_to_vec())?;
    ensure!(
        !root.try_exists()?,
        "Kubernetes slot already has a persisted assignment"
    );
    fs::rename(dir.path(), root)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignment_restores_the_latest_generation_without_any_ticket() -> Result<()> {
        let base = tempfile::tempdir()?;
        let root = base.path().join("0");
        let mut assignment = AssignJob {
            job_id: 11,
            attempt: 2,
            lease_id: 3,
            selection: Some(ubs_proto::worker::v1::ExecutionSelection {
                pool: "trusted-package".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        initialize(&root, &assignment)?;
        lease(&root, 4)?;
        assignment.lease_id = 4;
        assert_eq!(load_assignment(&root)?, assignment);
        assert!(initialize(&root, &assignment).is_err());
        assignment.capability_token = "do-not-persist".into();
        assert!(initialize(&base.path().join("1"), &assignment).is_err());
        assert!(!base.path().join("1").exists());
        Ok(())
    }
}
