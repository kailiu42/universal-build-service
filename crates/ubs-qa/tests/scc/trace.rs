use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{hex, read_json};

const CASES: &[(&str, u8, Outcome)] = &[
    ("bootstrap", 2, Outcome::Stable),
    ("semantic-change", 2, Outcome::Stable),
    ("unchanged-counter-sync", 2, Outcome::Stable),
    ("oscillating-w1-held", 1, Outcome::Held),
    ("oscillating-w2-discard", 2, Outcome::Discard),
    ("oscillating-w16-held", 16, Outcome::Held),
    ("cold-start", 2, Outcome::Blocked),
    ("failover", 2, Outcome::Stable),
    ("switch-in-flight", 2, Outcome::Superseded),
    ("rebuild", 2, Outcome::Stable),
];

type Artifacts = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Stable,
    Held,
    Discard,
    Blocked,
    Superseded,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trial {
    case: String,
    target: String,
    generation: u64,
    max_waves: u8,
    members: BTreeSet<String>,
    baseline: Artifacts,
    initial_epoch: u64,
    elapsed_ms: u64,
    peak_queue: u64,
    peak_candidate_bytes: u64,
    events: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Dispatch {
        generation: u64,
        job: u64,
        attempt: u32,
        epoch: u64,
        member: String,
        wave: u8,
        /// Named input RPMs mapped to downloaded payload digests.
        inputs: Artifacts,
    },
    Completion {
        job: u64,
        attempt: u32,
        result: Completion,
        output: Option<String>,
    },
    Topology {
        members: BTreeSet<String>,
    },
    Leader {
        epoch: u64,
    },
    CounterSync {
        job: u64,
        previous: u64,
        incoming: u64,
        retained: u64,
    },
    ReproducibilityProbe {
        first_job: u64,
        second_job: u64,
        environment: String,
        first_inputs: Artifacts,
        second_inputs: Artifacts,
        first_output: String,
        second_output: String,
    },
    Candidate {
        view: Artifacts,
    },
    External {
        operation: String,
        previous_generation: u64,
        generation: u64,
    },
    PublicSample {
        // Stable view identities read on both sides of a batch of public requests.
        before: String,
        after: String,
        download: Artifacts,
        index: Artifacts,
        published: Artifacts,
        outside_inputs: Artifacts,
        block_never_inputs: Artifacts,
    },
    UnrelatedCompletion {
        target: String,
        output: String,
    },
    Terminal {
        outcome: Outcome,
        wave: u8,
        reason: Option<String>,
        candidate_refs: u64,
        /// Per-member final expected input digests from independent resolution.
        expected_inputs: BTreeMap<String, Artifacts>,
    },
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Completion {
    Succeeded,
    Unchanged,
    Failed,
    Rejected,
}

struct Job<'a> {
    member: &'a str,
    wave: u8,
    inputs: &'a Artifacts,
    attempt: u32,
    epoch: u64,
    completion: Option<(Completion, Option<&'a str>)>,
}

#[derive(Debug, Serialize)]
struct Report<'a> {
    case: &'a str,
    target: &'a str,
    generation: u64,
    members: usize,
    logical_jobs: usize,
    attempts: u64,
    waves: u8,
    outcome: Outcome,
    freeze_reason: Option<&'a str>,
    elapsed_ms: u64,
    peak_queue: u64,
    peak_candidate_bytes: u64,
}

pub(super) fn verify(root: &Path) -> Result<serde_json::Value> {
    let trials: Vec<Trial> = read_json(&root.join("builds.json"))?;
    ensure!(
        trials.len() == CASES.len(),
        "missing or surplus build cases"
    );
    let report = CASES
        .iter()
        .map(|&(name, limit, outcome)| {
            trials
                .iter()
                .find(|trial| trial.case == name)
                .with_context(|| format!("missing case {name}"))?
                .verify(limit, outcome)
                .with_context(|| format!("case {name}"))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(serde_json::to_value(report)?)
}

fn valid(artifacts: &Artifacts) -> bool {
    artifacts
        .iter()
        .all(|(name, digest)| !name.is_empty() && hex(digest, 64))
}

impl Trial {
    fn verify(&self, limit: u8, required: Outcome) -> Result<Report<'_>> {
        ensure!(
            self.max_waves == limit
                && !self.target.is_empty()
                && self.generation > 0
                && self.initial_epoch > 0
                && self.members.len() >= 2
                && self.members.iter().all(|member| !member.is_empty())
                && self.elapsed_ms > 0
                && valid(&self.baseline),
            "missing build identity, time, or valid baseline"
        );
        let mut members: BTreeSet<&str> = self.members.iter().map(String::as_str).collect();
        let mut active = &self.members;
        let mut jobs: BTreeMap<u64, Job<'_>> = BTreeMap::new();
        let mut slots = BTreeSet::new();
        let mut latest = BTreeMap::new();
        let mut accepted = BTreeSet::new();
        let mut attempts = 0;
        let mut wave = 0;
        let mut epoch = self.initial_epoch;
        let mut candidate = &self.baseline;
        let mut terminal = None;
        let mut switched = false;
        let mut in_flight_at_switch = BTreeSet::new();
        let mut rejected_in_flight = false;
        let mut out_of_order = false;
        let mut retried_after_failover = false;
        let mut duplicate = false;
        let mut changes = 0;
        let mut synced = false;
        let mut nondeterministic = false;
        let mut unrelated = false;
        let mut topology = 0;
        let mut external = None;
        let mut baseline_view = None;
        let mut private_sample = false;
        let mut after_terminal = false;

        for event in &self.events {
            match event {
                Event::Dispatch {
                    generation,
                    job,
                    attempt,
                    epoch: dispatcher,
                    member,
                    wave: w,
                    inputs,
                } => {
                    ensure!(
                        terminal.is_none()
                            && !switched
                            && *generation == self.generation
                            && *job > 0
                            && *dispatcher == epoch
                            && *w > 0
                            && *w <= limit
                            && valid(inputs),
                        "out-of-budget, stale, or malformed dispatch"
                    );
                    if let Some(previous) = jobs.get_mut(job) {
                        ensure!(
                            previous.attempt.checked_add(1) == Some(*attempt)
                                && previous.member == member
                                && previous.wave == *w
                                && previous.inputs == inputs
                                && previous
                                    .completion
                                    .is_none_or(|(r, _)| r == Completion::Failed),
                            "retry changed slot, input, or consumed a completed job"
                        );
                        retried_after_failover |= epoch > previous.epoch
                            && previous
                                .completion
                                .is_some_and(|(r, _)| r == Completion::Failed);
                        previous.attempt = *attempt;
                        previous.epoch = epoch;
                        previous.completion = None;
                    } else {
                        ensure!(
                            *attempt == 1
                                && *w >= wave
                                && *w <= wave + 1
                                && active.contains(member)
                                && slots.insert((member.as_str(), *w)),
                            "new job reused a slot or skipped a wave"
                        );
                        wave = *w;
                        latest.insert(member.as_str(), *job);
                        jobs.insert(
                            *job,
                            Job {
                                member,
                                wave,
                                inputs,
                                attempt: *attempt,
                                epoch,
                                completion: None,
                            },
                        );
                    }
                    attempts += 1;
                }
                Event::Completion {
                    job: id,
                    attempt,
                    result,
                    output,
                } => {
                    let job = jobs.get_mut(id).context("completion without dispatch")?;
                    match result {
                        Completion::Rejected => {
                            ensure!(
                                *attempt > 0 && *attempt <= job.attempt && output.is_none(),
                                "invalid rejected completion"
                            );
                            rejected_in_flight |= in_flight_at_switch.contains(&(*id, *attempt));
                            out_of_order |= *attempt < job.attempt && job.completion.is_some();
                        }
                        Completion::Succeeded | Completion::Unchanged | Completion::Failed => {
                            let evidence = (*result, output.as_deref());
                            ensure!(
                                !switched
                                    && terminal.is_none()
                                    && job.attempt == *attempt
                                    && match result {
                                        Completion::Succeeded | Completion::Unchanged =>
                                            output.as_ref().is_some_and(|hash| hex(hash, 64)),
                                        _ => output.is_none(),
                                    },
                                "stale acceptance or missing output provenance"
                            );
                            if let Some(old) = job.completion {
                                ensure!(old == evidence, "duplicate completion changed result");
                                duplicate = true;
                            }
                            if let (Completion::Succeeded, Some(hash)) = evidence {
                                accepted.insert((job.member, hash));
                            }
                            job.completion = Some(evidence);
                        }
                    }
                }
                Event::Topology { members: next } => {
                    ensure!(
                        terminal.is_none()
                            && !switched
                            && !next.is_empty()
                            && next.iter().all(|member| !member.is_empty())
                            && active != next,
                        "invalid topology observation"
                    );
                    members.extend(next.iter().map(String::as_str));
                    active = next;
                    topology += 1;
                }
                Event::Leader { epoch: next } => {
                    ensure!(terminal.is_none() && *next > epoch, "epoch did not advance");
                    epoch = *next;
                }
                Event::CounterSync {
                    job,
                    previous,
                    incoming,
                    retained,
                } => {
                    let job = jobs.get(job).context("counter sync without job")?;
                    ensure!(
                        terminal.is_none()
                            && !switched
                            && previous != incoming
                            && previous == retained
                            && job
                                .completion
                                .is_some_and(|(r, hash)| r == Completion::Unchanged
                                    && self.baseline.get(job.member).map(String::as_str) == hash),
                        "counter sync did not retain the unchanged baseline"
                    );
                    synced = true;
                }
                Event::ReproducibilityProbe {
                    first_job,
                    second_job,
                    environment,
                    first_inputs,
                    second_inputs,
                    first_output,
                    second_output,
                } => {
                    ensure!(
                        *first_job > 0
                            && *second_job > 0
                            && first_job != second_job
                            && hex(environment, 64)
                            && !first_inputs.is_empty()
                            && valid(first_inputs)
                            && first_inputs == second_inputs
                            && hex(first_output, 64)
                            && hex(second_output, 64)
                            && first_output != second_output,
                        "non-determinism probe did not compare independent builds with the same inputs"
                    );
                    nondeterministic = true;
                }
                Event::Candidate { view } => {
                    ensure!(
                        terminal.is_none() && !switched && valid(view) && !view.is_empty(),
                        "invalid candidate snapshot"
                    );
                    for (member, hash) in view {
                        ensure!(
                            self.baseline.get(member) == Some(hash)
                                || accepted.contains(&(member.as_str(), hash.as_str())),
                            "candidate has no accepted output for its member"
                        );
                    }
                    changes += usize::from(candidate != view);
                    candidate = view;
                }
                Event::External {
                    operation,
                    previous_generation,
                    generation,
                } => {
                    ensure!(
                        external.is_none(),
                        "multiple external observations in one case"
                    );
                    match operation.as_str() {
                        "rebuild" => ensure!(
                            *generation == self.generation
                                && *previous_generation > 0
                                && previous_generation < generation
                                && jobs.is_empty(),
                            "authorized rebuild did not precede the new generation"
                        ),
                        "policy_change" => {
                            in_flight_at_switch.extend(
                                jobs.iter()
                                    .filter(|(_, job)| job.completion.is_none())
                                    .map(|(&id, job)| (id, job.attempt)),
                            );
                            ensure!(
                                *previous_generation == self.generation
                                    && *generation > self.generation
                                    && terminal.is_none()
                                    && !in_flight_at_switch.is_empty(),
                                "policy change did not replace an in-flight generation"
                            );
                            switched = true;
                        }
                        _ => bail!("unknown external observation"),
                    }
                    external = Some(operation.as_str());
                }
                Event::PublicSample {
                    before,
                    after,
                    download,
                    index,
                    published,
                    outside_inputs,
                    block_never_inputs,
                } => {
                    ensure!(
                        !before.is_empty() && !after.is_empty(),
                        "missing bracketing view"
                    );
                    if before != after {
                        continue;
                    }
                    let promoted =
                        terminal.is_some_and(|(outcome, _, _)| outcome == Outcome::Stable);
                    let visible = if promoted { candidate } else { &self.baseline };
                    ensure!(
                        download == visible
                            && index == visible
                            && published == visible
                            && outside_inputs == visible
                            && block_never_inputs == visible,
                        "public reader saw candidate, wrong generation, or mixed snapshot"
                    );
                    if terminal.is_none() && jobs.is_empty() && changes == 0 {
                        baseline_view.get_or_insert(before.as_str());
                    }
                    let original =
                        baseline_view.context("missing initial stable pointer sample")?;
                    if !promoted {
                        ensure!(
                            before == original,
                            "stable pointer changed without promotion"
                        );
                    } else if candidate != &self.baseline {
                        ensure!(
                            before != original,
                            "new artifacts served under the old stable pointer"
                        );
                    }
                    private_sample |= terminal.is_none() && candidate != &self.baseline;
                    after_terminal |= terminal.is_some();
                }
                Event::UnrelatedCompletion { target, output } => {
                    ensure!(
                        terminal
                            .is_some_and(|(r, _, _)| matches!(r, Outcome::Held | Outcome::Discard))
                            && !target.is_empty()
                            && target != &self.target
                            && hex(output, 64),
                        "unrelated completion did not follow a freeze"
                    );
                    unrelated = true;
                }
                Event::Terminal {
                    outcome,
                    wave: end,
                    reason,
                    candidate_refs,
                    expected_inputs,
                } => {
                    ensure!(
                        terminal.is_none()
                            && *outcome == required
                            && *end == wave
                            && expected_inputs.values().all(valid),
                        "wrong or duplicate terminal result"
                    );
                    if *outcome != Outcome::Superseded {
                        ensure!(
                            jobs.values().all(|job| job.completion.is_some()),
                            "terminal result has an unfinished job"
                        );
                    }
                    if *outcome == Outcome::Stable
                        || matches!(outcome, Outcome::Held | Outcome::Discard)
                    {
                        ensure!(
                            expected_inputs.keys().eq(active.iter()),
                            "missing final input comparison"
                        );
                        let fixed = expected_inputs.iter().all(|(member, expected)| {
                            latest
                                .get(member.as_str())
                                .and_then(|id| jobs.get(id))
                                .is_some_and(|job| {
                                    job.inputs == expected
                                        && job
                                            .completion
                                            .is_some_and(|(r, _)| r != Completion::Failed)
                                })
                        });
                        ensure!(
                            fixed == (*outcome == Outcome::Stable),
                            "promotion without a fixed point or freeze without unresolved differences"
                        );
                    }
                    match outcome {
                        Outcome::Stable => {
                            ensure!(
                                reason.is_none() && *candidate_refs == 0,
                                "promotion retained private candidate references"
                            );
                            for member in active {
                                let output = latest
                                    .get(member.as_str())
                                    .and_then(|id| jobs.get(id))
                                    .and_then(|job| match job.completion {
                                        Some((
                                            Completion::Succeeded | Completion::Unchanged,
                                            hash,
                                        )) => hash,
                                        _ => None,
                                    });
                                ensure!(
                                    output.is_some()
                                        && candidate.get(member).map(String::as_str) == output,
                                    "promotion missing the final output for {member}"
                                );
                            }
                        }
                        Outcome::Held | Outcome::Discard => ensure!(
                            wave == limit && (*candidate_refs > 0) == (*outcome == Outcome::Held),
                            "incorrect budget or candidate retention at freeze"
                        ),
                        Outcome::Blocked => ensure!(
                            jobs.is_empty() && self.baseline.is_empty() && *candidate_refs == 0,
                            "cold start incorrectly dispatched or published"
                        ),
                        Outcome::Superseded => ensure!(
                            switched && *candidate_refs == 0,
                            "policy switch did not fence old candidate"
                        ),
                    }
                    ensure!(
                        (*outcome == Outcome::Stable)
                            || reason.as_ref().is_some_and(|r| !r.is_empty()),
                        "missing terminal diagnostic"
                    );
                    terminal = Some((*outcome, *end, reason.as_deref()));
                }
            }
        }
        let (outcome, waves, freeze_reason) = terminal.context("missing terminal observation")?;
        ensure!(
            jobs.len() <= members.len() * usize::from(limit),
            "logical job budget exceeded"
        );
        ensure!(
            baseline_view.is_some()
                && after_terminal
                && (candidate == &self.baseline || private_sample),
            "missing contemporaneous public samples"
        );
        ensure!(
            jobs.is_empty()
                || (self.peak_queue > 0 && (changes == 0 || self.peak_candidate_bytes > 0)),
            "missing queue or candidate storage metrics"
        );
        match self.case.as_str() {
            "bootstrap" => {
                let replaced = jobs.values().any(|first| {
                    latest
                        .get(first.member)
                        .and_then(|id| jobs.get(id))
                        .is_some_and(|last| {
                            first.wave < last.wave
                                && first.inputs.iter().any(|(name, seed)| {
                                    !self.baseline.contains_key(name)
                                        && last.inputs.get(name).is_some_and(|local| {
                                            local != seed && candidate.get(name) == Some(local)
                                        })
                                })
                        })
                });
                ensure!(
                    replaced && private_sample && self.baseline.is_empty(),
                    "missing bootstrap-to-local consumption or cold candidate isolation"
                );
            }
            "semantic-change" => {
                ensure!(
                    !self.baseline.is_empty()
                        && self
                            .baseline
                            .iter()
                            .any(
                                |(name, old)| candidate.get(name).is_some_and(|new| new != old
                                    && jobs.values().any(|job| job.member != name
                                        && job.inputs.get(name) == Some(new)))
                            ),
                    "semantic change never reached a dependent job"
                )
            }
            "unchanged-counter-sync" => ensure!(
                synced && candidate == &self.baseline,
                "missing build-compare/counter-sync evidence"
            ),
            name if name.starts_with("oscillating-") => {
                ensure!(
                    unrelated && private_sample && changes > 0 && nondeterministic,
                    "missing non-determinism, candidate isolation, or independent progress"
                );
            }
            "failover" => ensure!(
                epoch > self.initial_epoch
                    && retried_after_failover
                    && duplicate
                    && out_of_order
                    && topology >= 2,
                "missing failover/retry, late or duplicate completion, or topology round trip"
            ),
            "switch-in-flight" => ensure!(
                rejected_in_flight && private_sample,
                "missing rejected in-flight attempt or pre-switch candidate observation"
            ),
            "rebuild" => ensure!(
                external == Some("rebuild") && !jobs.is_empty(),
                "missing authorized rebuild and dispatch"
            ),
            _ => {}
        }
        Ok(Report {
            case: &self.case,
            target: &self.target,
            generation: self.generation,
            members: members.len(),
            logical_jobs: jobs.len(),
            attempts,
            waves,
            outcome,
            freeze_reason,
            elapsed_ms: self.elapsed_ms,
            peak_queue: self.peak_queue,
            peak_candidate_bytes: self.peak_candidate_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatch(job: u64, member: &str, wave: u8, inputs: Artifacts) -> Event {
        Event::Dispatch {
            generation: 1,
            job,
            attempt: 1,
            epoch: 1,
            member: member.into(),
            wave,
            inputs,
        }
    }

    fn sample(view: &str, artifacts: &Artifacts) -> Event {
        Event::PublicSample {
            before: view.into(),
            after: view.into(),
            download: artifacts.clone(),
            index: artifacts.clone(),
            published: artifacts.clone(),
            outside_inputs: artifacts.clone(),
            block_never_inputs: artifacts.clone(),
        }
    }

    fn stable_trial() -> Trial {
        let old = "0".repeat(64);
        let new = "1".repeat(64);
        let baseline = BTreeMap::from([("a".into(), old.clone()), ("b".into(), old.clone())]);
        let candidate = BTreeMap::from([("a".into(), new.clone()), ("b".into(), old.clone())]);
        let a_inputs = BTreeMap::from([("b".into(), old)]);
        let b_inputs = BTreeMap::from([("a".into(), new.clone())]);
        Trial {
            case: "semantic-change".into(),
            target: "sandbox/R/x86_64".into(),
            generation: 1,
            max_waves: 2,
            members: ["a".into(), "b".into()].into(),
            initial_epoch: 1,
            elapsed_ms: 100,
            peak_queue: 1,
            peak_candidate_bytes: 1,
            events: vec![
                sample("old", &baseline),
                dispatch(1, "a", 1, a_inputs.clone()),
                Event::Completion {
                    job: 1,
                    attempt: 1,
                    result: Completion::Succeeded,
                    output: Some(new),
                },
                Event::Candidate {
                    view: candidate.clone(),
                },
                sample("old", &baseline),
                dispatch(2, "b", 1, b_inputs.clone()),
                Event::Completion {
                    job: 2,
                    attempt: 1,
                    result: Completion::Unchanged,
                    output: baseline.get("b").cloned(),
                },
                Event::Terminal {
                    outcome: Outcome::Stable,
                    wave: 1,
                    reason: None,
                    candidate_refs: 0,
                    expected_inputs: BTreeMap::from([
                        ("a".into(), a_inputs),
                        ("b".into(), b_inputs),
                    ]),
                },
                sample("new", &candidate),
            ],
            baseline,
        }
    }

    #[test]
    fn rejects_reused_or_out_of_budget_slots() -> Result<()> {
        let mut trial = stable_trial();
        assert_eq!(trial.verify(2, Outcome::Stable)?.logical_jobs, 2);
        for (wave, error) in [(1, "reused a slot"), (3, "out-of-budget")] {
            trial
                .events
                .insert(3, dispatch(3, "a", wave, Artifacts::new()));
            assert!(
                trial
                    .verify(2, Outcome::Stable)
                    .expect_err("accepted illegal dispatch")
                    .to_string()
                    .contains(error)
            );
            trial.events.remove(3);
        }
        Ok(())
    }

    #[test]
    fn rejects_candidate_leak_and_vacuous_private_sampling() {
        let mut trial = stable_trial();
        let Event::Candidate { view } = &trial.events[3] else {
            panic!("expected candidate");
        };
        trial.events[4] = sample("old", view);
        assert!(
            trial
                .verify(2, Outcome::Stable)
                .expect_err("accepted candidate leak")
                .to_string()
                .contains("public reader")
        );
        trial.events.remove(4);
        assert!(
            trial
                .verify(2, Outcome::Stable)
                .expect_err("accepted missing sample")
                .to_string()
                .contains("contemporaneous")
        );
    }

    #[test]
    fn rejects_promotion_that_missed_a_dependent_rebuild() {
        let mut trial = stable_trial();
        let Event::Dispatch { inputs, .. } = &mut trial.events[5] else {
            panic!("expected dispatch");
        };
        *inputs = trial.baseline.clone();
        assert!(
            trial
                .verify(2, Outcome::Stable)
                .expect_err("accepted premature promotion")
                .to_string()
                .contains("fixed point")
        );
    }

    #[test]
    fn promotion_requires_each_final_output_but_allows_partial_candidates() -> Result<()> {
        let mut trial = stable_trial();
        let Event::Candidate { view } = &mut trial.events[3] else {
            panic!("expected candidate");
        };
        let full = view.clone();
        view.remove("b");
        let partial = view.clone();
        trial.events.insert(7, Event::Candidate { view: full });
        trial.verify(2, Outcome::Stable)?;

        let Event::Completion { output, .. } = &mut trial.events[6] else {
            panic!("expected completion");
        };
        let retained = output.replace("2".repeat(64));
        assert!(
            trial
                .verify(2, Outcome::Stable)
                .expect_err("accepted an incorrect retained digest")
                .to_string()
                .contains("promotion missing the final output for b")
        );
        let Event::Completion { output, .. } = &mut trial.events[6] else {
            panic!("expected completion");
        };
        *output = retained;

        trial.events.remove(7);
        trial.events[8] = sample("new", &partial);
        assert!(
            trial
                .verify(2, Outcome::Stable)
                .expect_err("accepted a public snapshot missing unchanged b")
                .to_string()
                .contains("promotion missing the final output for b")
        );
        Ok(())
    }

    #[test]
    fn rejects_old_completion_after_policy_switch() {
        let mut trial = stable_trial();
        trial.events.insert(
            6,
            Event::External {
                operation: "policy_change".into(),
                previous_generation: 1,
                generation: 2,
            },
        );
        assert!(
            trial
                .verify(2, Outcome::Stable)
                .expect_err("accepted a stale completion")
                .to_string()
                .contains("stale acceptance")
        );
    }

    #[test]
    fn policy_switch_requires_rejection_of_an_attempt_in_flight_at_switch() -> Result<()> {
        let mut trial = stable_trial();
        trial.case = "switch-in-flight".into();
        trial.events.truncate(6);
        let Event::Dispatch { inputs, .. } = &trial.events[5] else {
            panic!("expected dispatch");
        };
        trial.events.extend([
            Event::Dispatch {
                generation: 1,
                job: 2,
                attempt: 2,
                epoch: 1,
                member: "b".into(),
                wave: 1,
                inputs: inputs.clone(),
            },
            Event::External {
                operation: "policy_change".into(),
                previous_generation: 1,
                generation: 2,
            },
            Event::Terminal {
                outcome: Outcome::Superseded,
                wave: 1,
                reason: Some("policy changed".into()),
                candidate_refs: 0,
                expected_inputs: BTreeMap::new(),
            },
            sample("old", &trial.baseline),
        ]);
        let rejection = |job, attempt| Event::Completion {
            job,
            attempt,
            result: Completion::Rejected,
            output: None,
        };
        for (job, attempt) in [(1, 1), (2, 1)] {
            trial.events.push(rejection(job, attempt));
            assert!(
                trial
                    .verify(2, Outcome::Superseded)
                    .expect_err("accepted rejection of an attempt not in flight at the switch")
                    .to_string()
                    .contains("missing rejected in-flight attempt")
            );
            trial.events.pop();
        }
        trial.events.push(rejection(2, 2));
        assert_eq!(
            trial.verify(2, Outcome::Superseded)?.outcome,
            Outcome::Superseded
        );
        Ok(())
    }
}
