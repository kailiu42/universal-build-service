use ubs_model::types::{FailureResolution, ResourceGrant, ResourceVector, RetryState};
use ubs_sizing::oom_retry;

fn grant(memory_bytes: u64) -> ResourceGrant {
    ResourceGrant {
        charged: ResourceVector {
            cpu_millis: 1000,
            memory_bytes,
            disk_bytes: 3 << 30,
        },
        jobs: 1,
        cpu_limit_millis: 2000,
    }
}

#[test]
fn oom_retry_doubles_the_actual_memory_only() {
    let result = oom_retry(grant(1024), RetryState::default(), 1, 4, Some(2048));
    let FailureResolution::Retry { state, floor, .. } = result else {
        panic!("exact memory cap must accept the retry: {result:?}");
    };
    assert_eq!(state.resource_retries, 1);
    assert_eq!(
        floor,
        ResourceVector {
            memory_bytes: 2048,
            cpu_millis: 0,
            disk_bytes: 0,
        },
    );
}

#[test]
fn oom_retry_stops_at_each_budget_and_when_doubling_cannot_be_honored() {
    for (memory, taken, attempt, max_attempts, cap_memory, reason_fragment) in [
        (1024, 3, 4, 8, None, "resource retry limit"),
        (1024, 1, 2, 2, None, "total attempt limit"),
        (u64::MAX / 2 + 1, 0, 1, 4, None, "cannot be doubled"),
        (0, 0, 1, 4, None, "cannot be doubled"),
        (1024, 0, 1, 4, Some(2047), "memory cap"),
    ] {
        let result = oom_retry(
            grant(memory),
            RetryState {
                resource_retries: taken,
            },
            attempt,
            max_attempts,
            cap_memory,
        );
        let FailureResolution::Stop { reason } = result else {
            panic!("must stop for {reason_fragment}: {result:?}");
        };
        assert!(reason.contains(reason_fragment), "{reason}");
    }

    assert!(matches!(
        oom_retry(
            grant(1024),
            RetryState {
                resource_retries: 2,
            },
            3,
            4,
            None
        ),
        FailureResolution::Retry {
            state: RetryState {
                resource_retries: 3,
            },
            ..
        }
    ));
}
