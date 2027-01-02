//! Classify Kubernetes observations without deriving results from log text.

use std::time::Duration;

use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// The Job and its Pod are independently observable through the API.
#[derive(Debug)]
pub(crate) enum Observation {
    Missing,
    DeadlineExceeded,
    WaitingForPod,
    Pod(Value, PodState),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PodState {
    pub(crate) scheduled: bool,
    pub(crate) outcome: Outcome,
}

/// Workload exit codes are opaque to the controller. The phase index refers
/// to the ordered phases supplied to the observer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Running,
    Succeeded,
    Unschedulable,
    ImagePull,
    OomKilled { phase: usize },
    DiskLimit,
    NodeFailure,
    Exited { phase: usize, code: i32 },
    Failed,
    DeadlineExceeded,
}

#[derive(Default)]
pub(crate) struct PhaseState {
    pub(crate) started: bool,
    pub(crate) terminated: bool,
    pub(crate) exit_code: Option<i32>,
}

pub(super) fn classify(pod: &Value, phases: &[&str]) -> PodState {
    let status = &pod["status"];
    let scheduled = pod["spec"]["nodeName"]
        .as_str()
        .is_some_and(|name| !name.is_empty())
        || condition(status, "PodScheduled", "True").is_some();
    PodState {
        scheduled,
        outcome: outcome(status, scheduled, phases),
    }
}

pub(crate) fn phase_state(pod: &Value, phases: &[&str], index: usize) -> PhaseState {
    let Some(container) = container_status(&pod["status"], phases, index) else {
        return PhaseState::default();
    };
    let termination = current_termination(container);
    PhaseState {
        started: container_started(container),
        terminated: termination.is_some(),
        exit_code: termination.and_then(process_exit),
    }
}

/// Timing and signal from the current container termination, when observable.
pub(super) fn container_measurements(
    pod: &Value,
    phases: &[&str],
    index: usize,
) -> (Option<Duration>, Option<i32>) {
    let Some(termination) =
        container_status(&pod["status"], phases, index).and_then(current_termination)
    else {
        return (None, None);
    };
    if synthetic_termination(termination) {
        return (None, None);
    }
    let timestamp = |field: &str| {
        let text = termination[field].as_str()?;
        if text == "0001-01-01T00:00:00Z" {
            return None;
        }
        OffsetDateTime::parse(text, &Rfc3339).ok()
    };
    let elapsed = timestamp("startedAt")
        .zip(timestamp("finishedAt"))
        .and_then(|(start, end)| Duration::try_from(end - start).ok());
    let signal = termination["signal"]
        .as_i64()
        .and_then(|signal| i32::try_from(signal).ok())
        .filter(|&signal| signal > 0);
    (elapsed, signal)
}

/// The Job controller can exceed its deadline before the Pod becomes terminal.
pub(super) fn deadline_exceeded(job: &Value) -> bool {
    ["Failed", "FailureTarget"].into_iter().any(|kind| {
        condition(&job["status"], kind, "True")
            .is_some_and(|condition| condition["reason"] == "DeadlineExceeded")
    })
}

fn outcome(status: &Value, scheduled: bool, phases: &[&str]) -> Outcome {
    let phase = status["phase"].as_str();
    if phase == Some("Succeeded") {
        return Outcome::Succeeded;
    }
    match status["reason"].as_str() {
        Some("DeadlineExceeded") => return Outcome::DeadlineExceeded,
        Some("Evicted") => {
            return if disk_limit_message(status["message"].as_str().unwrap_or_default()) {
                Outcome::DiskLimit
            } else {
                Outcome::NodeFailure
            };
        }
        Some("NodeLost" | "Shutdown" | "Preempted" | "TerminationByKubelet") => {
            return Outcome::NodeFailure;
        }
        _ => {}
    }

    let containers =
        || (0..phases.len()).filter_map(|i| container_status(status, phases, i).map(|c| (i, c)));
    for (phase, container) in containers() {
        if terminations(container).any(|state| state["reason"] == "OOMKilled") {
            return Outcome::OomKilled { phase };
        }
    }

    // A nonterminal DisruptionTarget can still be withdrawn.
    if phase == Some("Unknown")
        || (phase == Some("Failed")
            && (condition(status, "DisruptionTarget", "True").is_some()
                || containers().any(|(_, container)| {
                    terminations(container).any(|state| state["reason"] == "ContainerStatusUnknown")
                })))
    {
        return Outcome::NodeFailure;
    }
    for (phase, container) in containers() {
        if let Some(termination) = current_termination(container) {
            if let Some(code) = process_exit(termination)
                && code != 0
            {
                return Outcome::Exited { phase, code };
            }
            if !synthetic_termination(termination)
                && termination["signal"]
                    .as_i64()
                    .is_some_and(|signal| signal != 0)
            {
                return Outcome::Failed;
            }
        }
    }
    if phase == Some("Failed") {
        return Outcome::Failed;
    }
    if !scheduled
        && condition(status, "PodScheduled", "False")
            .is_some_and(|condition| condition["reason"] == "Unschedulable")
    {
        return Outcome::Unschedulable;
    }
    if containers().any(|(_, container)| {
        matches!(
            container["state"]["waiting"]["reason"].as_str(),
            Some(
                "ErrImagePull"
                    | "ImagePullBackOff"
                    | "ErrImageNeverPull"
                    | "InvalidImageName"
                    | "ImageInspectError"
                    | "RegistryUnavailable"
            )
        )
    }) {
        return Outcome::ImagePull;
    }
    Outcome::Running
}

fn disk_limit_message(message: &str) -> bool {
    message.starts_with("Pod ephemeral local storage usage exceeds the total limit of containers ")
        || message.starts_with("Usage of EmptyDir volume ")
            && message.contains(" exceeds the limit ")
        || message
            .strip_prefix("Container ")
            .is_some_and(|message| message.contains(" exceeded its local ephemeral storage limit "))
}

fn condition<'a>(status: &'a Value, kind: &str, state: &str) -> Option<&'a Value> {
    status["conditions"]
        .as_array()?
        .iter()
        .find(|condition| condition["type"] == kind && condition["status"] == state)
}

fn container_status<'a>(status: &'a Value, phases: &[&str], index: usize) -> Option<&'a Value> {
    let name = *phases.get(index)?;
    let group = if index + 1 == phases.len() {
        "containerStatuses"
    } else {
        "initContainerStatuses"
    };
    status[group]
        .as_array()?
        .iter()
        .find(|container| container["name"] == name)
}

fn current_termination(container: &Value) -> Option<&Value> {
    container["state"]
        .get("terminated")
        .filter(|termination| termination.is_object())
}

fn process_exit(termination: &Value) -> Option<i32> {
    if synthetic_termination(termination)
        || termination["reason"] == "OOMKilled"
        || termination["signal"]
            .as_i64()
            .is_some_and(|signal| signal != 0)
    {
        return None;
    }
    i32::try_from(termination["exitCode"].as_i64()?).ok()
}

fn synthetic_termination(termination: &Value) -> bool {
    matches!(
        termination["reason"].as_str(),
        Some("ContainerStatusUnknown" | "ContainerCannotRun" | "StartError")
    )
}

fn terminations(container: &Value) -> impl Iterator<Item = &Value> {
    ["state", "lastState"]
        .into_iter()
        .filter_map(move |key| container[key].get("terminated"))
        .filter(|termination| termination.is_object())
}

fn container_started(container: &Value) -> bool {
    container["started"] == true
        || container["state"]["running"].is_object()
        || terminations(container).any(|termination| {
            termination["startedAt"]
                .as_str()
                .is_some_and(|started| !started.is_empty() && started != "0001-01-01T00:00:00Z")
                || (!synthetic_termination(termination) && termination["exitCode"].is_i64())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn container_measurements_only_use_current_termination_and_valid_time_ranges() {
        for (state, started, reason, expected) in [
            (
                "state",
                "2026-12-30T23:59:59.750Z",
                "OOMKilled",
                (Some(Duration::from_millis(1_250)), Some(9)),
            ),
            ("state", "2027-01-01T00:00:00Z", "Error", (None, Some(9))),
            ("state", "0001-01-01T00:00:00Z", "Error", (None, Some(9))),
            (
                "state",
                "2026-12-30T23:59:59Z",
                "ContainerCannotRun",
                (None, None),
            ),
            ("lastState", "2026-12-30T23:59:59Z", "Error", (None, None)),
        ] {
            let pod = json!({"status": {"containerStatuses": [{
                "name": "upload",
                (state): {"terminated": {
                    "startedAt": started,
                    "finishedAt": "2026-12-31T00:00:01Z",
                    "reason": reason,
                    "signal": 9
                }}
            }]}});
            assert_eq!(container_measurements(&pod, &["upload"], 0), expected);
        }
    }

    #[test]
    fn only_expected_current_process_exits_are_reported() {
        for (name, state, reason, outcome) in [
            (
                "assemble",
                "state",
                "Error",
                Outcome::Exited { phase: 0, code: 73 },
            ),
            ("sidecar", "state", "Error", Outcome::Failed),
            ("assemble", "lastState", "Error", Outcome::Failed),
            ("assemble", "state", "StartError", Outcome::Failed),
            (
                "assemble",
                "state",
                "OOMKilled",
                Outcome::OomKilled { phase: 0 },
            ),
        ] {
            let pod = json!({"status": {
                "phase": "Failed",
                "initContainerStatuses": [{
                    "name": name, (state): {"terminated": {"reason": reason, "exitCode": 73}}
                }]
            }});
            assert_eq!(classify(&pod, &["assemble", "finish"]).outcome, outcome);
        }
    }

    #[test]
    fn disruption_is_a_node_failure_only_after_the_pod_has_stopped() {
        let mut pod = json!({"status": {
            "phase": "Running",
            "conditions": [{"type": "DisruptionTarget", "status": "True", "reason": "PreemptionByScheduler"}]
        }});
        assert_eq!(classify(&pod, &["run"]).outcome, Outcome::Running);
        pod["status"]["phase"] = json!("Failed");
        assert_eq!(classify(&pod, &["run"]).outcome, Outcome::NodeFailure);
    }
}
