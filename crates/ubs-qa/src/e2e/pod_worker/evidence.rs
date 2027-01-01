//! Reduce a continuous Pod watch to attempt identities, resources, and outcomes.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
pub(super) enum Scenario {
    Restart,
    Cancel,
    Success(usize),
    Oom,
    Disk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Budgets {
    pub(super) input: u64,
    pub(super) output: u64,
    pub(super) margin: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) memory: u64,
    pub(super) work: u64,
    pub(super) cpu_request: u64,
    pub(super) cpu_limit: u64,
    ephemeral_storage: u64,
}

impl Limits {
    fn from_pod(pod: &Value, budgets: Budgets) -> Result<Self> {
        let spec = &pod["spec"];
        let disk = |name| {
            named(&spec["volumes"], name)["emptyDir"]["sizeLimit"]
                .as_str()
                .and_then(quantity)
                .with_context(|| format!("missing {name} volume sizeLimit"))
        };
        let work = disk("work")?;
        ensure!(
            disk("input")? == budgets.input && disk("output")? == budgets.output,
            "input or output emptyDir differs from the configured budget"
        );
        let ephemeral_storage = work
            .checked_add(budgets.input)
            .and_then(|total| total.checked_add(budgets.output))
            .and_then(|total| total.checked_add(budgets.margin))
            .context("ephemeral-storage budget overflow")?;
        let build = &named(&spec["initContainers"], "build")["resources"];
        let memory = build["limits"]["memory"]
            .as_str()
            .and_then(quantity)
            .context("build memory limit is missing")?;
        let cpu = |resources: &Value, kind: &str| {
            let raw = resources[kind]["cpu"].as_str()?;
            if let Some(millis) = raw.strip_suffix('m') {
                return millis.parse::<u64>().ok().filter(|n| *n > 0);
            }
            raw.parse::<u64>()
                .ok()?
                .checked_mul(1000)
                .filter(|n| *n > 0)
        };
        let cpu_request = cpu(build, "requests").context("build CPU request is missing")?;
        let cpu_limit = cpu(build, "limits").context("build CPU limit is missing")?;
        ensure!(
            spec["initContainers"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(spec["containers"].as_array().into_iter().flatten())
                .all(|container| {
                    let resource = &container["resources"];
                    cpu(resource, "requests") == Some(cpu_request)
                        && cpu(resource, "limits") == Some(cpu_limit)
                        && ["requests", "limits"].into_iter().all(|kind| {
                            resource[kind]["ephemeral-storage"]
                                .as_str()
                                .and_then(quantity)
                                == Some(ephemeral_storage)
                                && resource[kind]["memory"].as_str().and_then(quantity)
                                    == Some(memory)
                        })
                }),
            "Pod phases do not share the admitted CPU, memory and ephemeral-storage budgets"
        );
        Ok(Self {
            memory,
            work,
            cpu_request,
            cpu_limit,
            ephemeral_storage,
        })
    }
}

struct Pod {
    uid: String,
    job_uid: String,
    job_name: String,
    attempt: (u64, u32),
    limits: Limits,
    running: bool,
    succeeded: bool,
    handed_off: bool,
    build_oom: bool,
    disk_evicted: bool,
    deleted: bool,
}

pub(super) struct Evidence {
    budgets: Budgets,
    pods: Vec<Pod>,
    lost: bool,
    restart_started: bool,
}

impl Evidence {
    pub(super) fn new(budgets: Budgets) -> Self {
        Self {
            budgets,
            pods: Vec::new(),
            lost: false,
            restart_started: false,
        }
    }

    pub(super) fn append(&mut self, event: &Value) -> Result<()> {
        let result = self.observe(event);
        self.lost |= result.is_err();
        result
    }

    fn observe(&mut self, event: &Value) -> Result<()> {
        let event_type = match event["type"].as_str() {
            Some("BOOKMARK") => return Ok(()),
            Some(kind @ ("ADDED" | "MODIFIED" | "DELETED")) => kind,
            _ => bail!("Pod watch lost continuity or delivered an invalid event"),
        };
        let object = &event["object"];
        ensure!(object["kind"] == "Pod", "invalid watched Pod");
        let meta = &object["metadata"];
        let owner = job_owner(meta)?;
        let job_name = identity(owner, "name")?;
        let attempt = attempt(job_name).context("invalid build Job name")?;
        let uid = identity(meta, "uid")?;
        let job_uid = identity(owner, "uid")?;
        let limits = Limits::from_pod(object, self.budgets)?;
        let status = &object["status"];
        let build_status = named(&status["initContainerStatuses"], "build");
        let build = &build_status["state"];
        let transfer = &named(&status["containerStatuses"], "transfer")["state"];
        let deleted = event_type == "DELETED";
        let succeeded = status["phase"] == "Succeeded";
        let handed_off = succeeded
            && build["terminated"]["exitCode"] == 0
            && transfer["terminated"]["exitCode"] == 0;
        let running =
            !deleted && meta["deletionTimestamp"].is_null() && build["running"].is_object();
        let build_oom = [build, &build_status["lastState"]]
            .into_iter()
            .any(|state| state["terminated"]["reason"] == "OOMKilled");
        let disk_evicted = status["reason"] == "Evicted"
            && status["message"].as_str().is_some_and(|message| {
                message.starts_with("Usage of EmptyDir volume \"work\" exceeds the limit ")
                    || message.starts_with(
                        "Pod ephemeral local storage usage exceeds the total limit of containers ",
                    )
            });
        if let Some(pod) = self.pods.iter_mut().find(|pod| pod.uid == uid) {
            ensure!(
                pod.job_uid == job_uid && pod.job_name == job_name && pod.limits == limits,
                "Pod changed Job identity or resource budgets"
            );
            if !pod.deleted && event_type != "ADDED" {
                pod.running = running;
                pod.succeeded |= succeeded;
                pod.handed_off |= handed_off;
                pod.build_oom |= build_oom;
                pod.disk_evicted |= disk_evicted;
                pod.deleted = deleted;
            }
            return Ok(());
        }
        ensure!(event_type == "ADDED", "watch missed original Pod add");
        ensure!(
            self.pods
                .iter()
                .all(|pod| pod.attempt != attempt && pod.job_uid != job_uid),
            "one attempt created multiple Pods"
        );
        self.pods.push(Pod {
            uid: uid.into(),
            job_uid: job_uid.into(),
            job_name: job_name.into(),
            attempt,
            limits,
            running,
            succeeded,
            handed_off,
            build_oom,
            disk_evicted,
            deleted,
        });
        Ok(())
    }

    pub(super) fn running_job(&self) -> Option<&str> {
        match self.pods.as_slice() {
            [pod] if pod.running => Some(&pod.job_name),
            _ => None,
        }
    }

    pub(super) fn attempts(&self) -> impl Iterator<Item = ((u64, u32), Limits)> + '_ {
        self.pods.iter().map(|pod| (pod.attempt, pod.limits))
    }

    pub(super) fn job_owners(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.pods
            .iter()
            .map(|pod| (pod.job_name.as_str(), pod.job_uid.as_str()))
    }

    pub(super) fn all_deleted(&self) -> bool {
        !self.pods.is_empty() && self.pods.iter().all(|pod| pod.deleted)
    }

    pub(super) fn restart_boundary(&mut self) -> Result<()> {
        ensure!(
            !self.lost && !self.restart_started && self.running_job().is_some(),
            "restart requires the original build to be running"
        );
        self.restart_started = true;
        Ok(())
    }

    pub(super) fn validate(&self, scenario: Scenario) -> Result<Value> {
        ensure!(
            !self.lost && self.all_deleted(),
            "missing continuous Pod retirement evidence"
        );
        let mut summary = match scenario {
            Scenario::Oom => {
                // A killed child may leave the build runner alive to transfer its
                // cgroup observations. OBS must confirm an OOM kill in either case.
                let [pod] = self.pods.as_slice() else {
                    bail!("expected one Pod for the OOM attempt");
                };
                ensure!(
                    !pod.disk_evicted && (pod.build_oom || pod.handed_off),
                    "expected a build-phase OOM or handoff of its cgroup observations"
                );
                json!({"build_container_oom_killed": pod.build_oom, "retry_started": false})
            }
            Scenario::Disk => {
                ensure!(
                    matches!(self.pods.as_slice(), [pod] if pod.disk_evicted && !pod.build_oom),
                    "expected one Pod evicted for exceeding its storage budget without an OOM"
                );
                json!({"storage_budget_eviction": true, "retry_started": false})
            }
            Scenario::Restart => {
                ensure!(
                    self.restart_started && matches!(self.pods.as_slice(), [pod] if pod.handed_off),
                    "restart did not retain the original Pod through successful transfer"
                );
                json!({"original_pod_succeeded": true})
            }
            Scenario::Cancel => {
                ensure!(
                    matches!(self.pods.as_slice(), [pod] if !pod.succeeded),
                    "cancellation did not delete exactly the original Pod without success"
                );
                json!({"original_pod_deleted": true})
            }
            Scenario::Success(count) => {
                ensure!(
                    self.pods.len() == count && self.pods.iter().all(|pod| pod.handed_off),
                    "watch did not observe the expected successful builds and transfers"
                );
                json!({"successful_transfers": count})
            }
        };
        summary["pod_count"] = json!(self.pods.len());
        summary["input_budget_bytes"] = json!(self.budgets.input);
        summary["output_budget_bytes"] = json!(self.budgets.output);
        summary["writable_layer_margin_bytes"] = json!(self.budgets.margin);
        summary["resources"] = json!(
            self.pods
                .iter()
                .map(|pod| json!({
                    "workspace_budget_bytes": pod.limits.work,
                    "ephemeral_storage_bytes": pod.limits.ephemeral_storage,
                    "memory_bytes": pod.limits.memory,
                    "cpu_request_millis": pod.limits.cpu_request,
                    "cpu_limit_millis": pod.limits.cpu_limit,
                }))
                .collect::<Vec<_>>()
        );
        Ok(summary)
    }
}

fn attempt(name: &str) -> Option<(u64, u32)> {
    let mut parts = name.strip_prefix("ubsb-")?.split('-');
    let job = u64::from_str_radix(parts.next()?, 16).ok()?;
    let number = u32::from_str_radix(parts.next()?, 16).ok()?;
    (parts.next().is_none() && job != 0 && number != 0).then_some((job, number))
}

pub(super) fn identity<'a>(meta: &'a Value, field: &str) -> Result<&'a str> {
    meta[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .with_context(|| format!("watch missing identity field {field}"))
}

fn job_owner(meta: &Value) -> Result<&Value> {
    let mut owners = meta["ownerReferences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|owner| owner["controller"] == true);
    match (owners.next(), owners.next()) {
        (Some(owner), None) if owner["apiVersion"] == "batch/v1" && owner["kind"] == "Job" => {
            Ok(owner)
        }
        _ => bail!("Pod watch did not identify a single controlling Job"),
    }
}

pub(super) fn named<'a>(group: &'a Value, name: &str) -> &'a Value {
    group
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["name"] == name)
        .unwrap_or(&Value::Null)
}

fn quantity(raw: &str) -> Option<u64> {
    let end = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let amount: u64 = raw[..end].parse().ok()?;
    let multiplier = match &raw[end..] {
        "" => 1,
        "k" => 1_000,
        "M" => 1_000_000,
        "G" => 1_000_000_000,
        "T" => 1_000_000_000_000,
        "P" => 1_000_000_000_000_000,
        "E" => 1_000_000_000_000_000_000,
        "Ki" => 1 << 10,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        "Ti" => 1 << 40,
        "Pi" => 1 << 50,
        "Ei" => 1 << 60,
        _ => return None,
    };
    amount.checked_mul(multiplier).filter(|bytes| *bytes > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;
    const BUDGETS: Budgets = Budgets {
        input: GIB,
        output: 2 * GIB,
        margin: GIB,
    };

    fn pod(ephemeral: &str) -> Value {
        let resources = json!({
            "requests": {"cpu": "1", "memory": "512Mi", "ephemeral-storage": ephemeral},
            "limits": {"cpu": "1500m", "memory": "512Mi", "ephemeral-storage": ephemeral},
        });
        json!({
            "kind": "Pod",
            "metadata": {
                "uid": "pod-original",
                "ownerReferences": [
                    {"controller": true, "apiVersion": "batch/v1", "kind": "Job",
                     "uid": "job-original", "name": "ubsb-29-1"}
                ],
            },
            "spec": {
                "volumes": [
                    {"name": "work", "emptyDir": {"sizeLimit": "3Gi"}},
                    {"name": "input", "emptyDir": {"sizeLimit": "1Gi"}},
                    {"name": "output", "emptyDir": {"sizeLimit": "2Gi"}},
                ],
                "initContainers": [
                    {"name": "fetch", "resources": resources},
                    {"name": "build", "resources": resources}
                ],
                "containers": [{"name": "transfer", "resources": resources}]
            },
            "status": {
                "phase": "Pending",
                "initContainerStatuses": [{"name": "build", "state": {"running": {}}}]
            }
        })
    }

    fn event(kind: &str, pod: &Value) -> Value {
        json!({"type": kind, "object": pod})
    }

    #[test]
    fn restart_accepts_only_the_original_successful_attempt() -> Result<()> {
        let mut trace = Evidence::new(BUDGETS);
        let mut original = pod("7Gi");
        trace.append(&event("ADDED", &original))?;
        trace.restart_boundary()?;
        original["status"] = json!({
            "phase": "Succeeded",
            "initContainerStatuses": [{"name": "build", "state": {"terminated": {"exitCode": 0}}}],
            "containerStatuses": [{"name": "transfer", "state": {"terminated": {"exitCode": 0}}}]
        });
        trace.append(&event("MODIFIED", &original))?;
        assert!(trace.validate(Scenario::Restart).is_err());
        trace.append(&event("DELETED", &original))?;
        trace.validate(Scenario::Restart)?;
        original["metadata"]["uid"] = json!("different-pod");
        assert!(trace.append(&event("ADDED", &original)).is_err());
        assert!(trace.validate(Scenario::Restart).is_err());
        Ok(())
    }

    #[test]
    fn aggregate_storage_covers_work_transfer_and_writable_layers_in_every_phase() {
        assert!(Limits::from_pod(&pod("7Gi"), BUDGETS).is_ok());
        assert!(Limits::from_pod(&pod("6Gi"), BUDGETS).is_err());
        let mut inconsistent = pod("7Gi");
        inconsistent["spec"]["containers"][0]["resources"]["requests"]["ephemeral-storage"] =
            json!("6Gi");
        assert!(Limits::from_pod(&inconsistent, BUDGETS).is_err());
    }

    #[test]
    fn a_watch_gap_is_not_repaired_by_later_deletion() -> Result<()> {
        let mut trace = Evidence::new(BUDGETS);
        let original = pod("7Gi");
        trace.append(&event("ADDED", &original))?;
        assert!(trace.append(&event("ERROR", &Value::Null)).is_err());
        trace.append(&event("DELETED", &original))?;
        assert!(trace.validate(Scenario::Cancel).is_err());
        Ok(())
    }

    #[test]
    fn exit_137_is_not_a_build_oom() -> Result<()> {
        for (reason, expected) in [("Error", false), ("OOMKilled", true)] {
            let mut trace = Evidence::new(BUDGETS);
            let mut original = pod("7Gi");
            trace.append(&event("ADDED", &original))?;
            original["status"] = json!({
                "phase": "Failed",
                "initContainerStatuses": [{"name": "build", "state":
                    {"terminated": {"exitCode": 137, "reason": reason}}}]
            });
            trace.append(&event("DELETED", &original))?;
            assert_eq!(trace.validate(Scenario::Oom).is_ok(), expected);
        }
        Ok(())
    }

    #[test]
    fn node_disk_pressure_is_not_a_workspace_budget_eviction() -> Result<()> {
        for (message, expected) in [
            ("The node was low on resource: ephemeral-storage.", false),
            (
                "Usage of EmptyDir volume \"work\" exceeds the limit \"3Gi\".",
                true,
            ),
        ] {
            let mut trace = Evidence::new(BUDGETS);
            let mut original = pod("7Gi");
            trace.append(&event("ADDED", &original))?;
            original["status"] =
                json!({"phase": "Failed", "reason": "Evicted", "message": message});
            trace.append(&event("DELETED", &original))?;
            assert_eq!(trace.validate(Scenario::Disk).is_ok(), expected);
        }
        Ok(())
    }
}
