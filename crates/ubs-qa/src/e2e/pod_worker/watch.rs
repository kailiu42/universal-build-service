use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    task::JoinHandle,
    time::{Instant, sleep},
};

use super::{
    Config, OWNER_SELECTOR,
    evidence::{Evidence, Limits, Scenario, identity},
    isolation,
};

#[derive(Default)]
struct Jobs {
    uids: BTreeMap<String, String>,
    deleted: BTreeSet<String>,
}

impl Jobs {
    fn append(&mut self, event: &Value) -> Result<()> {
        let kind = event["type"].as_str().context("missing Job event type")?;
        match kind {
            "BOOKMARK" => return Ok(()),
            "ADDED" | "MODIFIED" | "DELETED" => {}
            _ => bail!("Job watch failed"),
        }
        let job = &event["object"];
        ensure!(
            job["kind"] == "Job" && job["apiVersion"] == "batch/v1",
            "not a standard Job"
        );
        let meta = &job["metadata"];
        let name = identity(meta, "name")?;
        let uid = identity(meta, "uid")?;
        match self.uids.get(name) {
            Some(prior) => ensure!(prior == uid, "attempt Job was recreated"),
            None => {
                ensure!(kind == "ADDED", "Job watch missed an add event");
                self.uids.insert(name.into(), uid.into());
            }
        }
        if kind == "DELETED" {
            self.deleted.insert(name.into());
        }
        Ok(())
    }

    fn settled(&self) -> bool {
        !self.uids.is_empty() && self.uids.len() == self.deleted.len()
    }
}

struct Watch<T> {
    state: Arc<Mutex<T>>,
    reader: JoinHandle<Result<()>>,
}

impl<T> Drop for Watch<T> {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl<T: Send + 'static> Watch<T> {
    async fn start(
        config: &Config,
        path: &str,
        state: T,
        append: impl Fn(&mut T, &Value) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let query = reqwest::Url::parse_with_params(
            "http://localhost",
            [("labelSelector", OWNER_SELECTOR)],
        )?;
        let query = query.query().context("watch selector is missing")?;
        let list = config.raw(&format!("{path}?{query}")).await?;
        ensure!(
            list["items"].as_array().is_some_and(Vec::is_empty),
            "previous build objects still exist before submission"
        );
        let version = list["metadata"]["resourceVersion"]
            .as_str()
            .context("watch resourceVersion is missing")?;
        ensure!(
            !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()),
            "invalid resourceVersion"
        );
        // Start at the list revision even if submission beats TCP setup.
        // Relisting on HTTP 410 would turn missed events into false evidence.
        let url =
            format!("{path}?{query}&watch=true&allowWatchBookmarks=true&resourceVersion={version}");
        let mut child = config
            .kubectl()
            .args(["get", "--raw", &url])
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .context("Kubernetes watch stdout unavailable")?;
        let state = Arc::new(Mutex::new(state));
        let target = Arc::clone(&state);
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(line) = lines.next_line().await? {
                let event: Value =
                    serde_json::from_str(&line).context("invalid Kubernetes watch event")?;
                let mut state = target
                    .lock()
                    .map_err(|_| anyhow::anyhow!("watch state poisoned"))?;
                append(&mut *state, &event)?;
            }
            let status = child.wait().await?;
            bail!("Kubernetes watch disconnected ({status})")
        });
        Ok(Self { state, reader })
    }

    async fn alive(&mut self) -> Result<()> {
        if self.reader.is_finished() {
            (&mut self.reader).await??;
            bail!("Kubernetes watch ended before evidence was complete");
        }
        Ok(())
    }

    fn state(&self) -> Result<MutexGuard<'_, T>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("watch state poisoned"))
    }
}

pub(super) struct Observation {
    pods: Watch<Evidence>,
    jobs: Watch<Jobs>,
}

pub(super) struct Outcome {
    pub(super) summary: Value,
    pub(super) attempts: BTreeMap<(u64, u32), Limits>,
}

impl Observation {
    pub(super) async fn start(config: &Config) -> Result<Self> {
        let pods = format!("/api/v1/namespaces/{}/pods", config.namespace);
        let jobs = format!("/apis/batch/v1/namespaces/{}/jobs", config.namespace);
        let class = config.runtime_class.clone();
        let node = config.build_node.clone();
        let (pods, jobs) = tokio::try_join!(
            Watch::start(
                config,
                &pods,
                Evidence::new(config.budgets),
                move |evidence, event| {
                    if event["type"] != "BOOKMARK" {
                        let pod = &event["object"];
                        ensure!(
                            pod["spec"]["nodeName"].is_null()
                                || pod["spec"]["nodeName"] == node.as_str(),
                            "build Pod was scheduled outside the dedicated build node"
                        );
                        if event["type"] == "ADDED" {
                            isolation::validate_pod(pod, class.as_deref())?;
                        }
                    }
                    evidence.append(event)
                }
            ),
            Watch::start(config, &jobs, Jobs::default(), Jobs::append),
        )?;
        Ok(Self { pods, jobs })
    }

    pub(super) async fn alive(&mut self) -> Result<()> {
        self.pods.alive().await?;
        self.jobs.alive().await
    }

    pub(super) async fn running_job(&mut self) -> Result<Option<String>> {
        self.alive().await?;
        Ok(self.pods.state()?.running_job().map(str::to_owned))
    }

    pub(super) async fn mark_restart(&mut self) -> Result<()> {
        self.alive().await?;
        self.pods.state()?.restart_boundary()
    }

    pub(super) async fn settled(&mut self) -> Result<bool> {
        self.alive().await?;
        Ok(self.pods.state()?.all_deleted() && self.jobs.state()?.settled())
    }

    pub(super) async fn finish(mut self, scenario: Scenario, poll: Duration) -> Result<Outcome> {
        let end = Instant::now() + Duration::from_secs(90);
        while !self.settled().await? {
            ensure!(
                Instant::now() < end,
                "Job or Pod did not retire before the deadline"
            );
            sleep(poll).await;
        }
        self.alive().await?;
        let pods = self.pods.state()?;
        let jobs = self.jobs.state()?;
        let attempts: BTreeMap<_, _> = pods.attempts().collect();
        ensure!(
            attempts.len() == jobs.uids.len()
                && pods
                    .job_owners()
                    .all(|(name, uid)| jobs.uids.get(name).is_some_and(|job| job == uid)),
            "Kubernetes Jobs do not match the observed OBS attempts"
        );
        Ok(Outcome {
            summary: pods.validate(scenario)?,
            attempts,
        })
    }
}
