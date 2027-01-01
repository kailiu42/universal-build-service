use proptest::prelude::*;

use super::{Decision, Member, MemberState, decide};

const CLEAN: Member = Member {
    state: MemberState::Unspent,
    runnable: false,
    actual_diff: None,
    seed_gap: false,
};
const READY: Member = Member {
    runnable: true,
    ..CLEAN
};
const LIVE: Member = Member {
    state: MemberState::InFlight,
    ..CLEAN
};
const SPENT: Member = Member {
    state: MemberState::Spent,
    ..CLEAN
};

#[test]
fn bootstrap_can_dispatch_more_members_while_a_peer_is_running() {
    assert_eq!(
        decide(1, 2, &[LIVE, READY, READY]),
        Decision::Dispatch(vec![1, 2])
    );
    let feedback = Member {
        runnable: true,
        actual_diff: Some(true),
        ..SPENT
    };
    assert_eq!(decide(1, 2, &[feedback, LIVE]), Decision::Wait);
    assert_eq!(decide(1, 2, &[feedback, SPENT]), Decision::Advance);
    assert_eq!(decide(1, 1, &[feedback, SPENT]), Decision::Limit);
}

#[test]
fn uses_latest_actual_inputs_but_preserves_forced_rebuilds() {
    let stable_after_build = Member {
        runnable: true,
        actual_diff: Some(false),
        ..SPENT
    };
    let forced = Member {
        runnable: true,
        ..SPENT
    };
    assert_eq!(
        decide(1, 1, &[stable_after_build, CLEAN]),
        Decision::Promote
    );
    assert_eq!(decide(1, 1, &[stable_after_build, forced]), Decision::Limit);
    assert_eq!(
        decide(1, 2, &[stable_after_build, READY]),
        Decision::Dispatch(vec![1])
    );
}

#[test]
fn missing_seeds_and_external_waits_do_not_burn_a_wave_or_promote() {
    let unresolved = Member {
        state: MemberState::Unresolved,
        ..CLEAN
    };
    let external = Member {
        state: MemberState::Blocked,
        actual_diff: Some(true),
        ..CLEAN
    };
    let gap = Member {
        seed_gap: true,
        ..SPENT
    };
    assert_eq!(decide(1, 2, &[SPENT, unresolved]), Decision::Wait);
    assert_eq!(decide(2, 2, &[SPENT, external]), Decision::Wait);
    assert_eq!(decide(2, 2, &[gap, CLEAN]), Decision::Wait);
    assert_eq!(decide(2, 2, &[gap, READY]), Decision::Dispatch(vec![1]));
}

#[test]
fn a_failed_slot_is_not_a_limit_or_a_retry() {
    let failed = Member {
        state: MemberState::Failed,
        ..READY
    };
    assert_eq!(decide(2, 2, &[READY, LIVE, failed]), Decision::Failure);
}

fn members() -> impl Strategy<Value = Vec<Member>> {
    let states = prop_oneof![
        Just(MemberState::Unspent),
        Just(MemberState::Spent),
        Just(MemberState::InFlight),
        Just(MemberState::Failed),
        Just(MemberState::Unresolved),
        Just(MemberState::Blocked),
    ];
    let member = (
        states,
        any::<bool>(),
        proptest::option::of(any::<bool>()),
        any::<bool>(),
    )
        .prop_map(|(state, runnable, actual_diff, seed_gap)| Member {
            state,
            runnable,
            actual_diff,
            seed_gap,
        });
    proptest::collection::vec(member, 1..12)
}

proptest! {
    #[test]
    fn member_order_changes_only_dispatch_order(
        mut members in members(),
        limit in 1..=16u32,
        position in any::<u32>(),
    ) {
        let wave = position % limit + 1;
        let before = decide(wave, limit, &members);
        members.reverse();
        let after = decide(wave, limit, &members);
        match (before, after) {
            (Decision::Dispatch(before), Decision::Dispatch(mut after)) => {
                after.reverse();
                let last = members.len() - 1;
                prop_assert_eq!(before, after.into_iter().map(|i| last - i).collect::<Vec<_>>());
            }
            (before, after) => prop_assert_eq!(before, after),
        }
    }
}
