//! Allowed transitions of durable database state machines.

use ubs_model::{scc::RunState, types::TransferState};

/// Defines the allowed inserts and state-changing updates for a persisted state.
pub trait StateMachine: Copy + Eq + 'static {
    /// Name of the PostgreSQL table.
    const MACHINE: &'static str;
    /// All persisted states.
    const STATES: &'static [Self];
    /// States assigned to newly inserted rows.
    const INITIAL: &'static [Self];
    /// Legal `(old, new)` state changes, excluding same-state writes.
    const TRANSITIONS: &'static [(Self, Self)];

    /// Returns the exact state name stored in PostgreSQL.
    fn as_str(self) -> &'static str;

    /// Parses a persisted state name, returning `None` for an unknown name.
    fn from_db_str(value: &str) -> Option<Self> {
        Self::STATES
            .iter()
            .copied()
            .find(|state| state.as_str() == value)
    }

    /// Returns whether this pair represents a legal state change.
    fn allows(from: Self, to: Self) -> bool {
        Self::TRANSITIONS.contains(&(from, to))
    }
}

impl StateMachine for RunState {
    const MACHINE: &'static str = "scc_run";
    const STATES: &'static [Self] = &[
        Self::Running,
        Self::Stable,
        Self::Observed,
        Self::Held,
        Self::Discarded,
        Self::Superseded,
        Self::GraphChanged,
        Self::Failed,
    ];
    const INITIAL: &'static [Self] = &[Self::Running];
    const TRANSITIONS: &'static [(Self, Self)] = &[
        (Self::Running, Self::Stable),
        (Self::Running, Self::Observed),
        (Self::Running, Self::Held),
        (Self::Running, Self::Discarded),
        (Self::Running, Self::Superseded),
        (Self::Running, Self::GraphChanged),
        (Self::Running, Self::Failed),
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stable => "stable",
            Self::Observed => "observed",
            Self::Held => "held",
            Self::Discarded => "discarded",
            Self::Superseded => "superseded",
            Self::GraphChanged => "graph_changed",
            Self::Failed => "failed",
        }
    }
}

impl StateMachine for TransferState {
    const MACHINE: &'static str = "artifact_transfers";
    const STATES: &'static [Self] = &[
        Self::Preparing,
        Self::Verified,
        Self::Committed,
        Self::Aborted,
    ];
    const INITIAL: &'static [Self] = &[Self::Preparing];
    const TRANSITIONS: &'static [(Self, Self)] = &[
        (Self::Preparing, Self::Verified),
        (Self::Preparing, Self::Aborted),
        (Self::Verified, Self::Committed),
        (Self::Verified, Self::Aborted),
    ];

    fn as_str(self) -> &'static str {
        TransferState::as_str(self)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fmt::Debug;

    use proptest::prelude::*;
    use proptest::test_runner::RngSeed;

    use crate::build::jobs::BuildJobState;
    use crate::publish::PublishState;
    use crate::sign::SignTaskState;

    use super::*;

    fn check_machine<S: StateMachine + Debug>(terminals: &[S]) {
        let states: HashSet<_> = S::STATES.iter().map(|state| state.as_str()).collect();
        assert_eq!(states.len(), S::STATES.len(), "{}", S::MACHINE);
        let mut reachable: HashSet<_> = S::INITIAL.iter().map(|state| state.as_str()).collect();
        assert_eq!(reachable.len(), S::INITIAL.len(), "{}", S::MACHINE);
        assert!(reachable.is_subset(&states), "{}", S::MACHINE);
        let mut edges = HashSet::new();
        for &(from, to) in S::TRANSITIONS {
            assert_ne!(from, to, "{}", S::MACHINE);
            assert!(
                edges.insert((from.as_str(), to.as_str())),
                "duplicate {from:?} → {to:?}"
            );
            assert!(states.contains(from.as_str()) && states.contains(to.as_str()));
            assert!(!terminals.contains(&from), "terminal source {from:?}");
        }
        loop {
            let before = reachable.len();
            for &(from, to) in S::TRANSITIONS {
                if reachable.contains(from.as_str()) {
                    reachable.insert(to.as_str());
                }
            }
            if reachable.len() == before {
                break;
            }
        }
        assert_eq!(reachable, states, "{}", S::MACHINE);
        for &state in S::STATES {
            assert_eq!(S::from_db_str(state.as_str()), Some(state));
        }
        assert_eq!(S::from_db_str("not-a-state"), None);
    }

    #[test]
    fn machines_reach_all_states_without_stutters_or_terminal_exits() {
        check_machine(&[
            BuildJobState::Done,
            BuildJobState::Cancelled,
            BuildJobState::Failed,
        ]);
        check_machine(&[
            SignTaskState::Succeeded,
            SignTaskState::Failed,
            SignTaskState::Cancelled,
        ]);
        check_machine::<PublishState>(&[]);
        check_machine(&[TransferState::Committed, TransferState::Aborted]);
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            rng_seed: RngSeed::Fixed(0x4f42_5352),
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn transfer_sequences_require_verification_and_keep_terminal_outcomes(
            proposals in proptest::collection::vec(
                prop_oneof![
                    Just(TransferState::Preparing),
                    Just(TransferState::Verified),
                    Just(TransferState::Committed),
                    Just(TransferState::Aborted),
                ],
                1..64,
            )
        ) {
            let mut state = TransferState::Preparing;
            let mut verified = false;
            let mut committed = false;
            for proposed in proposals {
                if TransferState::allows(state, proposed) {
                    prop_assert!(!matches!(state, TransferState::Committed | TransferState::Aborted));
                    if proposed == TransferState::Committed {
                        prop_assert!(verified, "committed without verification");
                        prop_assert!(!committed, "committed more than once");
                        committed = true;
                    } else if proposed == TransferState::Verified {
                        verified = true;
                    }
                    state = proposed;
                }
            }
        }
    }
}
