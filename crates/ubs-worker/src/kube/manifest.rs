//! Ordinary, single-attempt Kubernetes Job templates.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::Kubernetes;

const JOB_TTL_SECONDS: u64 = 900;
const BUILD_CAPABILITIES: &[&str] = &[
    "SYS_ADMIN",
    "SYS_CHROOT",
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "SETUID",
    "SETGID",
    "FSETID",
    "SETFCAP",
    "KILL",
    "NET_ADMIN",
];

/// Absolute budgets, excluding RuntimeClass overhead (the API server adds it).
#[derive(Debug)]
pub(crate) struct JobSpec<'a> {
    pub name: &'a str,
    pub image: &'a str,
    pub phases: &'a [Phase<'a>],
    pub temporary_volumes: &'a [TemporaryVolume<'a>],
    pub charged_cpu_millis: u64,
    pub cpu_limit_millis: u64,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
    pub deadline_seconds: u64,
}

/// Trusted container configuration, with the image and resources supplied by the Job.
#[derive(Debug)]
pub(crate) struct Phase<'a> {
    pub name: &'a str,
    pub args: Value,
}

#[derive(Debug)]
pub(crate) struct TemporaryVolume<'a> {
    pub name: &'a str,
    pub size_limit_bytes: u64,
}

pub(super) fn labels(cfg: &Kubernetes) -> Value {
    json!({
        "app.kubernetes.io/name": "ubs-build",
        "ubs.build/owner": cfg.owner,
    })
}

pub(crate) fn job(cfg: &Kubernetes, spec: &JobSpec<'_>) -> Value {
    let mut containers = spec.phases.iter().map(|phase| container(spec, phase));
    let last = containers.next_back();
    let mut pod = json!({
        "os": {"name": "linux"},
        "restartPolicy": "Never",
        "terminationGracePeriodSeconds": 5,
        "automountServiceAccountToken": false,
        "enableServiceLinks": false,
        "nodeSelector": cfg.node_selector,
        "dnsPolicy": "None",
        "dnsConfig": {"nameservers": ["127.0.0.1"]},
        "hostAliases": [{"ip": cfg.storage_ip.to_string(), "hostnames": [cfg.storage_hostname]}],
        "securityContext": {"seccompProfile": {"type": "RuntimeDefault"}},
        "initContainers": containers.collect::<Vec<_>>(),
        "containers": last.into_iter().collect::<Vec<_>>(),
        "volumes": spec.temporary_volumes.iter().map(|volume| json!({
            "name": volume.name,
            "emptyDir": {"sizeLimit": volume.size_limit_bytes.to_string()},
        })).collect::<Vec<_>>(),
    });
    if let Some(class) = &cfg.runtime_class {
        pod["runtimeClassName"] = json!(class);
    } else {
        pod["hostUsers"] = json!(false);
    }
    let labels = labels(cfg);
    json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {"name": spec.name, "namespace": cfg.namespace, "labels": labels},
        "spec": {
            "parallelism": 1,
            "completions": 1,
            "backoffLimit": 0,
            "podReplacementPolicy": "Failed",
            "activeDeadlineSeconds": spec.deadline_seconds,
            "ttlSecondsAfterFinished": JOB_TTL_SECONDS,
            "template": {"metadata": {"labels": labels}, "spec": pod},
        },
    })
}

fn container(spec: &JobSpec<'_>, phase: &Phase<'_>) -> Value {
    let mut config = phase.args.clone();
    config["name"] = json!(phase.name);
    config["image"] = json!(spec.image);
    config["imagePullPolicy"] = json!("IfNotPresent");
    config["resources"] = json!({
        "requests": {
            "cpu": format!("{}m", spec.charged_cpu_millis),
            "memory": spec.memory_bytes.to_string(),
            "ephemeral-storage": spec.disk_bytes.to_string(),
        },
        "limits": {
            "cpu": format!("{}m", spec.cpu_limit_millis),
            "memory": spec.memory_bytes.to_string(),
            "ephemeral-storage": spec.disk_bytes.to_string(),
        },
    });
    config
}

pub(super) fn validate_pod_mode(cfg: &Kubernetes, pod: &Value) -> Result<()> {
    let spec = &pod["spec"];
    let userns = !cfg.is_kata();
    ensure!(
        spec["automountServiceAccountToken"] == false
            && spec["hostNetwork"] != true
            && spec["hostPID"] != true
            && spec["hostIPC"] != true
            && spec["securityContext"]["seccompProfile"]["type"] == "RuntimeDefault",
        "Kubernetes Pod departed from the isolation boundary"
    );
    if let Some(class) = &cfg.runtime_class {
        ensure!(
            spec["runtimeClassName"].as_str() == Some(class.as_str()) && spec["hostUsers"] != false,
            "Kubernetes Pod is not using the configured VM RuntimeClass"
        );
    } else {
        ensure!(
            spec["runtimeClassName"].is_null() && spec["hostUsers"] == false,
            "Kubernetes Pod is not using the configured user namespace"
        );
    }
    for container in spec["initContainers"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(
            spec["containers"]
                .as_array()
                .context("missing Pod containers")?,
        )
    {
        let security = &container["securityContext"];
        let admin = security["capabilities"]["add"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|cap| cap == "SYS_ADMIN"));
        ensure!(
            security["privileged"] != true
                && (security["seccompProfile"].is_null()
                    || security["seccompProfile"]["type"] == "RuntimeDefault")
                && if userns && admin {
                    security["procMount"] == "Unmasked"
                        && cfg.apparmor_profile.as_deref().is_some_and(|profile| {
                            security["appArmorProfile"]["type"] == "Localhost"
                                && security["appArmorProfile"]["localhostProfile"] == profile
                        })
                } else {
                    security["procMount"].is_null() || security["procMount"] == "Default"
                },
            "Kubernetes Pod container security context does not match its isolation mode"
        );
    }
    Ok(())
}

/// Package-specific commands, projections and mount visibility.
pub(super) fn package_job(cfg: &Kubernetes, spec: &JobSpec<'_>, work_bytes: u64) -> Value {
    let mount = |name: &str, path: &str, read_only: bool| json!({"name": name, "mountPath": path, "readOnly": read_only});
    let storage_mounts = |data, ticket| {
        vec![
            data,
            mount("job", "/job", true),
            mount(ticket, "/ticket", true),
        ]
    };
    let phase = |name, volume_mounts: Vec<Value>, build: bool| {
        let mut security = json!({
            "runAsUser": 0,
            "runAsGroup": 0,
            "privileged": false,
            "allowPrivilegeEscalation": false,
            "readOnlyRootFilesystem": true,
            "capabilities": {"drop": ["ALL"]},
        });
        let mut env = Vec::new();
        if cfg.is_kata() {
            env.push(json!({"name": "UBS_POD_ISOLATION", "value": "kata"}));
        }
        if build {
            security["capabilities"]["add"] = json!(BUILD_CAPABILITIES);
            if !cfg.is_kata() {
                security["procMount"] = json!("Unmasked");
                security["appArmorProfile"] =
                    json!({"type": "Localhost", "localhostProfile": cfg.apparmor_profile});
            }
            env.push(json!({"name": "LIBMOUNT_FORCE_MOUNT2", "value": "always"}));
        }
        Phase {
            name,
            args: json!({
                "command": ["/usr/local/bin/ubs-worker"],
                "args": ["pod", name],
                "workingDir": if build { "/work" } else { "/" },
                "volumeMounts": volume_mounts,
                "securityContext": security,
                "env": env,
            }),
        }
    };
    let phases = [
        phase(
            "fetch",
            storage_mounts(mount("input", "/input", false), "fetch-ticket"),
            false,
        ),
        phase(
            "build",
            vec![
                mount("work", "/work", false),
                mount("input", "/input", true),
                mount("output", "/output", false),
            ],
            true,
        ),
        phase(
            "transfer",
            storage_mounts(mount("output", "/output", true), "transfer-ticket"),
            false,
        ),
    ];
    let temporary_volumes = [
        TemporaryVolume {
            name: "work",
            size_limit_bytes: work_bytes,
        },
        TemporaryVolume {
            name: "input",
            size_limit_bytes: cfg.input_bytes(),
        },
        TemporaryVolume {
            name: "output",
            size_limit_bytes: cfg.output_bytes(),
        },
    ];
    let ticket = |name, items| {
        json!({
            "name": name,
            "secret": {"secretName": spec.name, "defaultMode": 0o400, "items": items},
        })
    };
    let mut manifest = job(
        cfg,
        &JobSpec {
            phases: &phases,
            temporary_volumes: &temporary_volumes,
            ..*spec
        },
    );
    let Some(volumes) = manifest["spec"]["template"]["spec"]["volumes"].as_array_mut() else {
        unreachable!("Job manifest always contains a volume array");
    };
    volumes.extend([
        json!({
            "name": "job",
            "configMap": {
                "name": spec.name,
                "defaultMode": 0o444,
                "items": [{"key": "input.gz", "path": "input.gz"}],
            },
        }),
        ticket("fetch-ticket", json!([{"key": "token", "path": "token"}])),
        ticket(
            "transfer-ticket",
            json!([
                {"key": "token", "path": "token"},
                {"key": "upload", "path": "upload"},
            ]),
        ),
    ]);
    manifest
}
