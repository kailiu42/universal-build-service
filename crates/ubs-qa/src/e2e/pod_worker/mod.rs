//! Per-build Kubernetes Job acceptance on a disposable cluster.

mod evidence;
mod isolation;
mod lifecycle;
mod packages;
mod watch;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::Url;
use serde_json::Value;
use tokio::{process::Command, time::timeout};

use super::{Placement, Run};
use evidence::{Budgets, Scenario};
use watch::Observation;

pub(super) const PACKAGE_STEPS: &[(&str, &[&str])] = packages::STEPS;
pub(super) const ISOLATION_STEPS: &[(&str, &[&str])] = &[("pod.isolation", &["pod.preflight"])];
pub(super) const STEPS: &[(&str, &[&str])] = &[
    ("auth.token", &[]),
    ("osc.whois", &["auth.token"]),
    ("pod.preflight", &["osc.whois"]),
    ("base.project", &["pod.preflight"]),
    ("base.upload", &["base.project"]),
    ("base.ready", &["base.upload"]),
    ("pod.restart", &["base.ready"]),
    ("pod.cancel", &["base.ready"]),
];

pub(super) const SIZING_STEPS: &[(&str, &[&str])] = &[
    ("auth.token", &[]),
    ("osc.whois", &["auth.token"]),
    ("pod.preflight", &["osc.whois"]),
    ("pod.rpm.seed", &["pod.preflight"]),
    ("pod.rpm.build", &["pod.rpm.seed"]),
    ("pod.rpm.install", &["pod.rpm.build"]),
    ("pod.debian.seed", &["pod.preflight"]),
    ("pod.debian.build", &["pod.debian.seed"]),
    ("pod.debian.install", &["pod.debian.build"]),
    ("pod.oom", &["pod.rpm.install", "pod.debian.install"]),
    ("pod.disk", &["pod.rpm.install", "pod.debian.install"]),
];

const MIB: u64 = 1024 * 1024;
const CONTROL_NS: &str = "ubs";
const OWNER_SELECTOR: &str = "app.kubernetes.io/name=ubs-build,ubs.build/owner=qa-pod-worker";
const BUILD_NODE_LABEL: &str = "ubs.io.node-restriction.kubernetes.io/build";
const CONTROL_NODE_LABEL: &str = "ubs.io.node-restriction.kubernetes.io/qa-control";

pub(super) struct Config {
    work: PathBuf,
    api: Url,
    pool: String,
    namespace: String,
    deployment: String,
    build_node: String,
    budgets: Budgets,
    runtime_class: Option<String>,
}

impl Config {
    pub(super) fn load(work: &Path) -> Result<Self> {
        let work = work.canonicalize()?;
        let env = fs::read_to_string(work.join("deploy.env"))?;
        let value = |key: &str| {
            env.lines()
                .filter_map(|line| line.split_once('='))
                .find_map(|(name, value)| (name == key).then_some(value))
        };
        let get = |key: &str| {
            value(key).with_context(|| format!("Pod worker deployment is missing {key}"))
        };
        let dns_label = |name: &str| {
            let byte_ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
            name.len() <= 63
                && name.bytes().next().is_some_and(byte_ok)
                && name.bytes().last().is_some_and(byte_ok)
                && name.bytes().all(|b| byte_ok(b) || b == b'-')
        };
        let mode = fs::read_to_string(work.join("mode"))?;
        let runtime_class = match (mode.trim(), value("KATA_RUNTIME_CLASS")) {
            ("userns", None) => None,
            ("kata", Some(class)) if dns_label(class) => Some(class.to_owned()),
            _ => bail!("userns must omit RuntimeClass and Kata must set a DNS-label RuntimeClass"),
        };
        let namespace = value("BUILD_NAMESPACE").unwrap_or("ubs-builds");
        let deployment = get("POD_WORKER_DEPLOYMENT")?;
        let deployment = deployment.strip_prefix("deployment/").unwrap_or(deployment);
        let build_node = get("BUILD_NODE")?;
        for name in [namespace, deployment, build_node] {
            ensure!(
                dns_label(name),
                "invalid namespace, Deployment or build node name"
            );
        }
        let bytes = |key: &str, default: &str| {
            value(key)
                .unwrap_or(default)
                .parse::<u64>()?
                .checked_mul(MIB)
                .filter(|n| *n > 0)
                .with_context(|| format!("invalid {key}"))
        };
        Ok(Self {
            work,
            api: crate::http::credential_url(get("API_URL")?)?,
            pool: get("POD_WORKER_POOL")?.to_owned(),
            namespace: namespace.to_owned(),
            deployment: deployment.to_owned(),
            build_node: build_node.to_owned(),
            budgets: Budgets {
                input: bytes("INPUT_BUDGET_MIB", "1024")?,
                output: bytes("OUTPUT_BUDGET_MIB", "1024")?,
                margin: bytes("DISK_OVERHEAD_MIB", "4096")?,
            },
            runtime_class,
        })
    }

    pub(super) fn work(&self) -> &Path {
        &self.work
    }

    pub(super) fn pool(&self) -> &str {
        &self.pool
    }

    pub(super) fn execution_provider(&self) -> &str {
        if self.runtime_class.is_some() {
            "k8s-kata"
        } else {
            "k8s-userns"
        }
    }

    pub(super) fn check_api(&self, api: &Url) -> Result<()> {
        ensure!(
            api == &self.api,
            "API differs from the disposable Pod worker deployment"
        );
        Ok(())
    }

    fn kubectl(&self) -> Command {
        let mut cmd = Command::new("kubectl");
        cmd.arg("--kubeconfig")
            .arg(self.work.join("kubeconfig"))
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    async fn command(&self, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
        let output = timeout(limit, self.kubectl().args(args).output())
            .await
            .context("Kubernetes request timed out")??;
        ensure!(
            output.status.success(),
            "Kubernetes request failed: {}",
            output.status
        );
        Ok(output.stdout)
    }

    async fn get(&self, args: &[&str]) -> Result<Value> {
        let body = self.command(args, Duration::from_secs(20)).await?;
        serde_json::from_slice(&body).context("invalid Kubernetes response")
    }

    async fn raw(&self, path: &str) -> Result<Value> {
        self.get(&["get", "--raw", path]).await
    }

    async fn deployment(&self) -> Result<Value> {
        self.get(&[
            "-n",
            CONTROL_NS,
            "get",
            "deployment",
            &self.deployment,
            "-o",
            "json",
        ])
        .await
    }

    async fn preflight(&self, run: &Run) -> Result<()> {
        let version = self.raw("/version").await?;
        let git_version = version["gitVersion"]
            .as_str()
            .context("Kubernetes version absent")?;
        let minor = version["minor"]
            .as_str()
            .context("Kubernetes minor version absent")?;
        ensure!(
            version["major"] == "1"
                && minor.trim_end_matches('+').parse::<u16>()? >= 36
                && git_version.contains("+k3s"),
            "requires K3s ≥1.36"
        );
        let deployment = self.deployment().await?;
        let pods = self
            .get(&["-n", CONTROL_NS, "get", "pods", "-o", "json"])
            .await?;
        let nodes = self.raw("/api/v1/nodes").await?;
        let nodes = nodes["items"]
            .as_array()
            .context("missing node inventory")?;
        let (build, trusted): (Vec<_>, Vec<_>) = nodes
            .iter()
            .partition(|n| n["metadata"]["labels"][BUILD_NODE_LABEL] == "true");
        ensure!(
            build.len() == 1
                && build[0]["metadata"]["name"] == self.build_node.as_str()
                && trusted.len() == 1
                && trusted[0]["metadata"]["labels"][CONTROL_NODE_LABEL] == "true"
                && build[0]["metadata"]["labels"][CONTROL_NODE_LABEL].is_null()
                && nodes
                    .iter()
                    .all(|node| node["status"]["conditions"].as_array().is_some_and(
                        |conditions| conditions
                            .iter()
                            .any(|condition| condition["type"] == "Ready"
                                && condition["status"] == "True")
                    )),
            "requires a ready build node separate from the ready trusted node"
        );
        if let Some(class) = &self.runtime_class {
            self.raw(&format!("/apis/node.k8s.io/v1/runtimeclasses/{class}"))
                .await?;
        }
        for pod in pods["items"]
            .as_array()
            .context("missing control plane Pod inventory")?
        {
            ensure!(
                !build
                    .iter()
                    .any(|node| pod["spec"]["nodeName"] == node["metadata"]["name"]),
                "a trusted UBS service is on a build node"
            );
        }
        ensure!(
            deployment["spec"]["replicas"] == 1
                && deployment["spec"]["strategy"]["type"] == "Recreate"
                && deployment["status"]["readyReplicas"] == 1,
            "the Pod worker must be a ready single-replica Recreate controller"
        );
        for suffix in ["job", "pod", "input", "ticket", "access"] {
            let policy = self
                .get(&[
                    "get",
                    "validatingadmissionpolicy",
                    &format!("ubs-build-{}-{suffix}", self.namespace),
                    "-o",
                    "json",
                ])
                .await?;
            let binding = self
                .get(&[
                    "get",
                    "validatingadmissionpolicybinding",
                    &format!("ubs-build-{}-{suffix}", self.namespace),
                    "-o",
                    "json",
                ])
                .await?;
            let typing = &policy["status"]["typeChecking"];
            ensure!(
                policy["spec"]["failurePolicy"] == "Fail"
                    && typing.is_object()
                    && typing["expressionWarnings"]
                        .as_array()
                        .is_none_or(Vec::is_empty)
                    && binding["spec"]["validationActions"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == "Deny"))
                    && binding["spec"]["policyName"] == policy["metadata"]["name"],
                "sandbox admission policy {suffix} is absent, not Deny, or has CEL warnings"
            );
        }
        let network = self
            .get(&["-n", &self.namespace, "get", "networkpolicy", "-o", "json"])
            .await?;
        isolation::validate_network(&network)?;
        let uid = self
            .raw(&format!("/api/v1/namespaces/{}", self.namespace))
            .await?;
        let scope = isolation::Scope {
            commit: fs::read_to_string(self.work.join("commit"))?
                .trim()
                .to_owned(),
            namespace_uid: uid["metadata"]["uid"]
                .as_str()
                .context("namespace UID missing")?
                .into(),
            kubernetes: git_version.to_owned(),
            image: deployment["spec"]["template"]["spec"]["containers"][0]["image"]
                .as_str()
                .context("controller image missing")?
                .into(),
            mode: if self.runtime_class.is_some() {
                "kata"
            } else {
                "userns"
            }
            .into(),
            node_uid: evidence::identity(&build[0]["metadata"], "uid")?.into(),
            runtime_class: self.runtime_class.clone(),
        };
        ensure!(
            scope.image.contains("@sha256:"),
            "Pod worker image is not digest pinned"
        );
        let scope = serde_json::to_vec_pretty(&scope)?;
        fs::write(run.private.join("pod-scope.json"), &scope)?;
        if let Some(path) = std::env::var_os("UBS_QA_POD_SCOPE") {
            fs::write(path, &scope)?;
        }
        Ok(())
    }
}

fn config(run: &Run) -> Result<&Config> {
    let Placement::Pod(config) = &run.placement else {
        bail!("Pod worker deployment configuration absent");
    };
    Ok(config)
}

pub(super) async fn step(run: &mut Run, id: &str) -> Result<()> {
    let scenario = match id {
        "pod.preflight" => return config(run)?.preflight(run).await,
        "pod.isolation" => return isolation::verify(run, config(run)?),
        "pod.restart" => return lifecycle::run(run, Scenario::Restart).await,
        "pod.cancel" => return lifecycle::run(run, Scenario::Cancel).await,
        "pod.oom" => return lifecycle::run(run, Scenario::Oom).await,
        "pod.disk" => return lifecycle::run(run, Scenario::Disk).await,
        "pod.rpm.build" => Scenario::Success(1),
        "pod.debian.build" => Scenario::Success(3),
        "pod.arch.build" | "pod.alpine.build" => Scenario::Success(2),
        id if id.starts_with("pod.") => return packages::step(run, id).await,
        _ => bail!("unknown Pod worker step"),
    };
    let observation = Observation::start(config(run)?).await?;
    packages::step(run, id).await?;
    let mut evidence = observation.finish(scenario, run.poll).await?;
    if let Some(sizing) = lifecycle::match_package_attempts(run, id, &evidence).await? {
        evidence.summary["sizing"] = sizing;
    }
    save(run, &evidence.summary)
}

fn save(run: &Run, summary: &Value) -> Result<()> {
    fs::write(
        run.artifacts.join(format!("{}.json", run.step)),
        serde_json::to_vec_pretty(summary)?,
    )?;
    Ok(())
}
