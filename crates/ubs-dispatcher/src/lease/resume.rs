//! Resume request deduplication and replica-local evidence of original assignments.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use time::OffsetDateTime;
use ubs_db::build::jobs::JobLease;
use ubs_model::types::{Attempt, JobId, LeaseId, ResourceGrant};
use ubs_proto::execution::{RECOVERY_PROOF_BYTES, Selection};
use ubs_proto::worker::v1::ResumeJob;
use uuid::Uuid;

// Bound outstanding evidence even if many workers disconnect before lease expiry.
const MAX_BINDINGS: usize = 65_536;

pub(crate) struct Owner {
    pub(crate) worker_id: String,
    pub(crate) subject: String,
    pub(crate) incarnation: String,
}

pub(crate) struct Original {
    pub(crate) owner: Arc<Owner>,
    pub(crate) selection: Selection,
    pub(crate) digest: [u8; 32],
    pub(crate) grant: ResourceGrant,
    pub(crate) inputs_digest: [u8; 32],
    pub(crate) recovery_proof_digest: Option<[u8; 32]>,
}

pub(crate) fn mint_recovery_proof() -> (Vec<u8>, [u8; 32]) {
    // Two independent random UUIDs provide 244 random bits after version and
    // variant bits. Only the digest is retained by the dispatcher.
    let mut proof = Vec::with_capacity(RECOVERY_PROOF_BYTES);
    proof.extend_from_slice(Uuid::new_v4().as_bytes());
    proof.extend_from_slice(Uuid::new_v4().as_bytes());
    let digest = Sha256::digest(&proof).into();
    (proof, digest)
}

struct Entry {
    deadline: OffsetDateTime,
    original: Arc<Original>,
}

type LeaseKey = (JobId, Attempt, LeaseId);

fn key(lease: JobLease) -> LeaseKey {
    (lease.job.id, lease.job.attempt, lease.lease_id)
}

#[derive(Default)]
struct Entries {
    by_lease: HashMap<LeaseKey, Entry>,
    expiry: BTreeSet<(OffsetDateTime, LeaseKey)>,
}

impl Entries {
    fn expire(&mut self, now: OffsetDateTime) {
        while let Some(&(deadline, lease)) = self.expiry.first() {
            if deadline > now {
                break;
            }
            self.expiry.pop_first();
            self.by_lease.remove(&lease);
        }
    }

    fn remove(&mut self, lease: JobLease) -> Option<Entry> {
        let key = key(lease);
        let entry = self.by_lease.remove(&key)?;
        self.expiry.remove(&(entry.deadline, key));
        Some(entry)
    }
}

/// Non-authoritative evidence: PostgreSQL still fences lease reads and writes.
/// A missing entry (including after a replica restart) never permits recovery.
#[derive(Default)]
pub(crate) struct Bindings(Mutex<Entries>);

impl Bindings {
    pub(crate) fn remember(
        &self,
        lease: JobLease,
        deadline: OffsetDateTime,
        original: Arc<Original>,
        now: OffsetDateTime,
    ) -> bool {
        let mut entries = self.0.lock().expect("resume bindings poisoned");
        entries.expire(now);
        let key = key(lease);
        if deadline <= now
            || entries.by_lease.len() >= MAX_BINDINGS
            || entries.by_lease.contains_key(&key)
        {
            return false;
        }
        entries.expiry.insert((deadline, key));
        entries.by_lease.insert(key, Entry { deadline, original });
        true
    }

    pub(crate) fn get(
        &self,
        lease: JobLease,
        owner: &Owner,
        digest: &[u8],
        recovery_proof: &[u8],
        now: OffsetDateTime,
    ) -> Option<Arc<Original>> {
        let mut entries = self.0.lock().expect("resume bindings poisoned");
        entries.expire(now);
        let original = &entries.by_lease.get(&key(lease))?.original;
        if original.owner.worker_id != owner.worker_id
            || original.owner.subject != owner.subject
            || original.digest.as_slice() != digest
        {
            return None;
        }
        original
            .selection
            .validate_recovery_proof(recovery_proof)
            .ok()?;
        if original.owner.incarnation != owner.incarnation {
            if recovery_proof.is_empty() {
                return None;
            }
            let expected = original.recovery_proof_digest.as_ref()?;
            let provided: [u8; 32] = Sha256::digest(recovery_proof).into();
            if !bool::from(expected.ct_eq(&provided)) {
                return None;
            }
        }
        Some(Arc::clone(original))
    }

    /// Refresh or rotate only the proven lease. Call after the database commits.
    pub(crate) fn update(
        &self,
        previous: JobLease,
        lease: JobLease,
        deadline: OffsetDateTime,
        now: OffsetDateTime,
    ) -> bool {
        let mut entries = self.0.lock().expect("resume bindings poisoned");
        let Some(mut entry) = entries.remove(previous) else {
            return false;
        };
        if deadline <= now {
            return false;
        }
        entry.deadline = deadline;
        let key = key(lease);
        entries.expiry.insert((deadline, key));
        entries.by_lease.insert(key, entry);
        true
    }

    pub(crate) fn remove(&self, lease: JobLease) {
        self.0
            .lock()
            .expect("resume bindings poisoned")
            .remove(lease);
    }

    pub(crate) fn expire(&self, now: OffsetDateTime) {
        self.0.lock().expect("resume bindings poisoned").expire(now);
    }
}

/// What to do with a distinct attempt in a resume request.
#[derive(Debug, PartialEq)]
pub(crate) enum Action {
    /// Check ownership and try to hand over the newest entry for this job.
    Candidate(ResumeJob),
    /// Discard this older attempt without checking ownership.
    Discard(ResumeJob),
}

/// The number of resume entries exceeds the advertised slots.
#[derive(Debug)]
pub(crate) struct TooManyEntries;

impl fmt::Display for TooManyEntries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("resume entry count exceeds slots")
    }
}

impl std::error::Error for TooManyEntries {}

/// Picks the greatest `(attempt, lease_id)` for each job and discards older attempts.
///
/// A duplicate of the same attempt gets no reply of its own: a `CancelJob`
/// names the attempt, not the lease, so it could cancel the resumed assignment.
///
/// # Errors
///
/// Returns [`TooManyEntries`] if the raw entry count exceeds `slots`.
pub(crate) fn select(
    mut jobs: Vec<ResumeJob>,
    slots: u32,
) -> Result<impl ExactSizeIterator<Item = Action>, TooManyEntries> {
    if jobs.len() > usize::try_from(slots).unwrap_or(usize::MAX) {
        return Err(TooManyEntries);
    }

    jobs.sort_unstable_by_key(|job| (job.job_id, Reverse((job.attempt, job.lease_id))));
    jobs.dedup_by_key(|job| (job.job_id, job.attempt));

    let mut previous_job = None;
    Ok(jobs.into_iter().map(move |job| {
        if previous_job.replace(job.job_id) == Some(job.job_id) {
            Action::Discard(job)
        } else {
            Action::Candidate(job)
        }
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use proptest::prelude::*;
    use time::Duration;
    use ubs_model::types::{
        DiskClass, ExecutionClass, ExecutionOffer, ExecutionProvider, IsolationPolicy,
        OfferedWorkload, PackageFormat, ResourceVector,
    };

    use super::*;

    fn original() -> Arc<Original> {
        let selection = Selection {
            provider: ExecutionProvider::Kvm,
            execution_class: ExecutionClass::Kvm,
            offer: ExecutionOffer {
                arch: "x86_64".parse().unwrap(),
                workload: OfferedWorkload::Package {
                    format: PackageFormat::Rpm,
                },
                profile_digest: "0".repeat(64).parse().unwrap(),
                features: Vec::new(),
                disk_classes: vec![DiskClass::Fixed { bytes: 1_024 }],
            },
            required_features: Vec::new(),
            isolation: IsolationPolicy::Kvm,
            pool: "build".into(),
        };
        Arc::new(Original {
            owner: Arc::new(Owner {
                worker_id: "worker-a".into(),
                subject: "subject-a".into(),
                incarnation: "process-a".into(),
            }),
            digest: selection.digest(),
            selection,
            grant: ResourceGrant {
                charged: ResourceVector {
                    cpu_millis: 1_000,
                    memory_bytes: 1_024,
                    disk_bytes: 1_024,
                },
                jobs: 1,
                cpu_limit_millis: 1_000,
            },
            inputs_digest: [1; 32],
            recovery_proof_digest: None,
        })
    }

    #[test]
    fn resume_evidence_requires_the_original_owner_and_exact_assignment() {
        let bindings = Bindings::default();
        let original = original();
        let lease = JobLease::from_wire(1, 1, 1).unwrap();
        let now = OffsetDateTime::UNIX_EPOCH;
        assert!(bindings.remember(
            lease,
            now + Duration::minutes(1),
            Arc::clone(&original),
            now
        ));

        for (job, attempt, generation) in [(2, 1, 1), (1, 2, 1), (1, 1, 2)] {
            let other = JobLease::from_wire(job, attempt, generation).unwrap();
            assert!(
                bindings
                    .get(other, &original.owner, &original.digest, &[], now)
                    .is_none()
            );
        }
        for (worker_id, subject, incarnation) in [
            ("worker-b", "subject-a", "process-a"),
            ("worker-a", "subject-b", "process-a"),
            ("worker-a", "subject-a", "process-b"),
        ] {
            let other = Owner {
                worker_id: worker_id.into(),
                subject: subject.into(),
                incarnation: incarnation.into(),
            };
            assert!(
                bindings
                    .get(lease, &other, &original.digest, &[], now)
                    .is_none()
            );
        }
        assert!(
            bindings
                .get(lease, &original.owner, &[], &[], now)
                .is_none()
        );
        assert!(
            bindings
                .get(lease, &original.owner, &original.digest, &[], now)
                .is_some()
        );
    }

    #[test]
    fn lease_rotation_keeps_evidence_only_for_its_new_generation_and_deadline() {
        let bindings = Bindings::default();
        let original = original();
        let old = JobLease::from_wire(1, 1, 1).unwrap();
        let new = JobLease::from_wire(1, 1, 2).unwrap();
        let now = OffsetDateTime::UNIX_EPOCH;
        assert!(bindings.remember(old, now + Duration::minutes(1), Arc::clone(&original), now));
        assert!(bindings.update(old, new, now + Duration::minutes(2), now));
        assert!(
            bindings
                .get(old, &original.owner, &original.digest, &[], now)
                .is_none()
        );
        bindings.remove(old);
        assert!(
            bindings
                .get(
                    new,
                    &original.owner,
                    &original.digest,
                    &[],
                    now + Duration::minutes(1)
                )
                .is_some()
        );
        assert!(
            bindings
                .get(
                    new,
                    &original.owner,
                    &original.digest,
                    &[],
                    now + Duration::minutes(2)
                )
                .is_none()
        );
    }

    fn entry(job_id: u64, attempt: u32, lease_id: u64) -> ResumeJob {
        ResumeJob {
            job_id,
            attempt,
            lease_id,
            selection_digest: Vec::new(),
            recovery_proof: Vec::new(),
        }
    }

    #[test]
    fn counts_duplicate_entries_against_slots() {
        let jobs = vec![entry(1, 1, 1), entry(1, 1, 1)];
        assert!(matches!(select(jobs, 1), Err(TooManyEntries)));
    }

    #[test]
    fn newest_attempt_wins_before_lease_generation() {
        let jobs = vec![
            entry(1, 1, 9),
            entry(1, 2, 1),
            entry(1, 2, 3),
            entry(1, 1, 8),
        ];
        let candidates: Vec<_> = select(jobs, 4)
            .expect("four slots")
            .filter_map(|action| match action {
                Action::Candidate(job) => Some(job),
                Action::Discard(_) => None,
            })
            .collect();
        assert_eq!(candidates, [entry(1, 2, 3)]);
    }

    proptest! {
        #[test]
        fn selects_one_newest_entry_per_job_and_discards_only_older_attempts(
            entries in prop::collection::vec((0u64..6, 0u32..6, 0u64..6), 0..64),
        ) {
            let jobs: Vec<_> = entries
                .iter()
                .map(|&(job, attempt, lease)| entry(job, attempt, lease))
                .collect();
            let slots = u32::try_from(entries.len()).expect("small resume list");
            let actions = select(jobs, slots).expect("one slot per entry");
            prop_assert!(actions.len() <= entries.len());

            let mut selected = BTreeMap::new();
            let mut discarded = BTreeSet::new();
            for action in actions {
                match action {
                    Action::Candidate(job) => {
                        let newest = entries
                            .iter()
                            .filter(|&&(id, _, _)| id == job.job_id)
                            .map(|&(_, attempt, lease)| (attempt, lease))
                            .max();
                        prop_assert_eq!(Some((job.attempt, job.lease_id)), newest);
                        prop_assert_eq!(selected.insert(job.job_id, job.attempt), None);
                    }
                    Action::Discard(job) => {
                        prop_assert!(discarded.insert((job.job_id, job.attempt)));
                    }
                }
            }

            let mut expected_discards = BTreeSet::new();
            for (job, attempt, _) in entries {
                let selected_attempt = selected.get(&job).copied();
                prop_assert!(selected_attempt.is_some(), "missing candidate for job {}", job);
                if selected_attempt != Some(attempt) {
                    expected_discards.insert((job, attempt));
                }
            }
            prop_assert_eq!(discarded, expected_discards);
        }
    }
}
