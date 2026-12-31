use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::Result;
use serde::{Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest as _, Sha256 as Hasher};
use sqlx::PgTransaction;
use ubs_db::build::{
    BuildError, SchedulerEpoch, Target,
    diagnostics::{DecisionEvidence, DecisionInput, SchedulerReason, store_decisions_with_reasons},
    jobs::JobAttempt,
    prpa_state::{DecisionGeneration, PrpaStateUpdate},
    reasons::{BuildReason, PackageChange, ReasonWrite},
    scheduling::SchedulingTarget,
};
use ubs_db::source::meta::FlagSpec;
use ubs_model::types::{Attempt, JobId, MultibuildName, PackageCode, Rev, Sha256};

use crate::{
    conflict::{CheckConflict, ConflictCause},
    core::{
        JobRequest, LinkOrigin,
        check::Blockers,
        rebuild::{ChangeKind, RebuildReason},
    },
    expand::Expanded,
    meta::Comparison,
    sources::Prepared,
};

use super::{States, build_info};

const CHECKPOINT_KEY: &str = "diagnostics_v1";

pub(super) struct EnqueueReason<'a> {
    pub package_id: i64,
    pub package_name: &'a MultibuildName,
    pub job_id: JobId,
    pub reason: BuildReason,
}

pub(super) fn build_reason(
    request: &JobRequest,
    time: i64,
    comparison: &Comparison,
) -> BuildReason {
    let oldsource = match (request.reason, comparison) {
        (RebuildReason::SourceChange, Comparison::SourceChanged { oldsource }) => {
            Some(oldsource.clone())
        }
        _ => None,
    };
    let packagechange = if request.reason == RebuildReason::MetaChange {
        request
            .packagechange
            .iter()
            .map(|entry| PackageChange {
                change: match entry.change {
                    ChangeKind::Md5sum => "md5sum",
                    ChangeKind::Added => "added",
                    ChangeKind::Removed => "removed",
                }
                .to_owned(),
                key: entry.key.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };
    BuildReason {
        explain: request.reason.as_str().to_owned(),
        time,
        oldsource,
        packagechange,
    }
}

pub(super) fn clear(lastcheck: &mut Option<Value>) {
    if let Some(checkpoint) = lastcheck.as_mut().and_then(Value::as_object_mut) {
        checkpoint.remove(CHECKPOINT_KEY);
    }
}

// The caller owns the whole transaction, including jobs and outbox events.
// Propagating an error before commit rolls back those writes as well.
pub(super) async fn store(
    tx: &mut PgTransaction<'_>,
    epoch: &SchedulerEpoch,
    target: &Target,
    base: Option<DecisionGeneration>,
    update: &PrpaStateUpdate,
    evidence: &BTreeMap<MultibuildName, DecisionEvidence<'_>>,
    reasons: &[EnqueueReason<'_>],
) -> Result<()> {
    let reasons: Vec<_> = reasons
        .iter()
        .map(|entry| ReasonWrite {
            package_id: entry.package_id,
            package_name: entry.package_name,
            job_id: entry.job_id,
            reason: &entry.reason,
        })
        .collect();
    store_decisions_with_reasons(tx, epoch, target, base, update, evidence, &reasons)
        .await
        .map(|_| ())
        .map_err(|error| match error {
            BuildError::Conflict => CheckConflict::new(ConflictCause::Snapshot).into(),
            _ => error.into(),
        })
}

#[derive(Default)]
struct Fingerprint {
    digest: Hasher,
    buffer: Vec<u8>,
}

impl Fingerprint {
    fn bytes(&mut self, input: &[u8]) {
        Self::frame(&mut self.digest, input);
    }

    fn json(&mut self, input: &impl Serialize) -> Result<()> {
        self.buffer.clear();
        serde_json::to_writer(&mut self.buffer, input)?;
        Self::frame(&mut self.digest, &self.buffer);
        Ok(())
    }

    fn frame(digest: &mut Hasher, input: &[u8]) {
        digest.update((input.len() as u64).to_be_bytes());
        digest.update(input);
    }

    fn finish(self) -> Sha256 {
        let mut hex = String::with_capacity(64);
        for byte in self.digest.finalize() {
            write!(hex, "{byte:02x}").expect("writing to String cannot fail");
        }
        hex.try_into()
            .expect("SHA-256 output is lowercase hexadecimal")
    }
}

struct FlagInputs<'a>(&'a [FlagSpec]);

impl Serialize for FlagInputs<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|rule| {
            (
                rule.kind.as_str(),
                rule.state.as_str(),
                rule.repository.as_ref().map(|repo| repo.as_str()),
                rule.arch.as_ref().map(|arch| arch.as_str()),
            )
        }))
    }
}

pub(super) fn versions(
    path: &[SchedulingTarget],
    states: &States,
    prepared: &Prepared,
    expanded: &Expanded,
    update: &PrpaStateUpdate,
) -> Result<BTreeMap<MultibuildName, DecisionInput>> {
    if update.dirty {
        return Ok(BTreeMap::new());
    }
    let target = &path[0];
    let mut prefix = Fingerprint::default();
    prefix.bytes(b"ubs-scheduler-input-v1");
    prefix.json(&(
        target.target.repository_id,
        &prepared.target,
        target.project_kind,
        target.block,
        target.rebuild,
        target.linked_build,
        FlagInputs(&prepared.project_flags),
    ))?;
    prefix.json(&prepared.config)?;
    prefix.json(&prepared.other_configs)?;
    // Sources::load_solv loads exactly one snapshot per path entry, in order.
    // Even a failed solve depends on this ordered pool of providers.
    prefix.bytes(&(path.len() as u64).to_be_bytes());
    for (repo, snapshot) in path.iter().zip(&prepared.solv) {
        prefix.json(&(
            repo.target.repository_id,
            &snapshot.target,
            snapshot.generation,
        ))?;
        if repo.target != target.target {
            prefix.json(
                &states
                    .get(&repo.target.repository_id)
                    .and_then(|state| state.lastcheck.as_ref()?.get("notready")),
            )?;
        }
    }
    let lastcheck = update.lastcheck.as_ref().unwrap_or(&Value::Null);
    let mut inputs = BTreeMap::new();
    for name in update.packstatus.packages.keys() {
        let package = &prepared.packages[name];
        let Some(revision) = &package.revision else {
            continue; // No numbered revision can identify this evidence.
        };
        let origin = match package.origin {
            LinkOrigin::Own => "own",
            LinkOrigin::Direct => "direct",
            LinkOrigin::Indirect => "indirect",
        };
        let mut hash = Fingerprint {
            digest: prefix.digest.clone(),
            buffer: std::mem::take(&mut prefix.buffer),
        };
        hash.json(&(
            name,
            &package.origin_project,
            origin,
            revision.rev,
            &revision.srcmd5,
            &revision.vrev,
            &package.srcmd5,
            &package.verifymd5,
            &package.vrev,
            &package.selected_file,
            package.aggregate_links(),
            FlagInputs(&package.flags),
        ))?;
        hash.json(&build_info(expanded, name).map(|info| &info.build_dependencies))?;
        hash.json(&(
            lastcheck["aggregate_transfers"].get(name.as_str()),
            lastcheck["release_transfers"].get(name.as_str()),
        ))?;
        prefix.buffer = std::mem::take(&mut hash.buffer);
        inputs.insert(
            name.clone(),
            DecisionInput {
                rev: revision.rev,
                version: hash.finish(),
            },
        );
    }
    Ok(inputs)
}

#[derive(Serialize)]
struct CheckpointInput<'a> {
    rev: Rev,
    version: &'a Sha256,
}

struct Checkpoint<'a>(&'a BTreeMap<MultibuildName, DecisionInput>);

impl Serialize for Checkpoint<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(name, input)| {
            (
                name,
                CheckpointInput {
                    rev: input.rev,
                    version: &input.version,
                },
            )
        }))
    }
}

pub(super) fn set_checkpoint(
    lastcheck: &mut Value,
    inputs: &BTreeMap<MultibuildName, DecisionInput>,
) -> Result<()> {
    lastcheck[CHECKPOINT_KEY] = serde_json::to_value(Checkpoint(inputs))?;
    Ok(())
}

pub(super) fn exhausted_attempt(record: &Value) -> Option<JobAttempt> {
    let id = record.get("job")?.as_i64()?;
    let attempt = u32::try_from(record.get("attempt")?.as_u64()?).ok()?;
    Some(JobAttempt {
        id: JobId::new(id),
        attempt: Attempt::new(attempt),
    })
}

pub(super) fn evidence<'a>(
    statuses: &PrpaStateUpdate,
    inputs: &'a BTreeMap<MultibuildName, DecisionInput>,
    blockers: &'a Blockers,
    missing: &'a BTreeMap<MultibuildName, Vec<SchedulerReason>>,
    jobs: &BTreeMap<&MultibuildName, JobAttempt>,
) -> BTreeMap<MultibuildName, DecisionEvidence<'a>> {
    inputs
        .iter()
        .map(|(name, input)| {
            let reasons = match statuses.packstatus.packages[name].code {
                PackageCode::Blocked => blockers.get(name),
                PackageCode::Unresolvable => missing.get(name),
                _ => None,
            };
            (
                name.clone(),
                DecisionEvidence {
                    input,
                    reasons: reasons.map_or(&[], Vec::as_slice),
                    job: jobs.get(name).copied(),
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Fingerprint;

    #[test]
    fn fingerprint_preserves_order_and_component_boundaries() {
        let digest = |fields: [&[u8]; 2]| {
            let mut hash = Fingerprint::default();
            for field in fields {
                hash.bytes(field);
            }
            hash.finish()
        };
        assert_ne!(digest([b"ab", b"c"]), digest([b"a", b"bc"]));
        assert_ne!(digest([b"ab", b"c"]), digest([b"c", b"ab"]));
    }
}
