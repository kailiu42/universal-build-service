use std::fs;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::{
    CONTROL_NS, Scenario, config,
    evidence::Limits,
    save,
    watch::{Observation, Outcome},
};
use crate::e2e::{Run, p2_source::bff::Browser};

const FIXTURE: &str = include_str!("../../../e2e/fixtures/pod-worker/lifecycle.spec");
const PRESSURE_FIXTURE: &str = include_str!("../../../e2e/fixtures/pod-worker/pressure.spec");
const HOLDING: &str = "ubs-pod-worker: holding live build";
const CANCEL_CLEANUP: Duration = Duration::from_secs(120);
const CANCEL_OBSERVE: Duration = Duration::from_secs(180);

#[derive(Deserialize)]
struct History {
    current: Option<CurrentAttempt>,
    resource_retries: Option<u32>,
    profile: Option<Peaks>,
    builds: Vec<Build>,
}

#[derive(Deserialize)]
struct CurrentAttempt {
    #[serde(flatten)]
    id: Identity,
    state: String,
    wait_reason: Option<String>,
    grant: Option<Grant>,
}

#[derive(Deserialize)]
struct Identity {
    job_id: u64,
    attempt: u32,
}

impl Identity {
    fn key(&self) -> (u64, u32) {
        (self.job_id, self.attempt)
    }
}

#[derive(Deserialize)]
struct Build {
    #[serde(flatten)]
    id: Identity,
    outcome: String,
    grant: Option<Grant>,
    failure_class: Option<String>,
    oom_kills: Option<u64>,
    #[serde(flatten)]
    peaks: Peaks,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Peaks {
    memory_peak: Option<u64>,
    disk_peak: Option<u64>,
}

#[derive(Deserialize)]
struct Grant {
    charged: Charge,
    cpu_limit_millis: u64,
    jobs: u32,
}

#[derive(Deserialize)]
struct Charge {
    cpu_millis: u64,
    memory_bytes: u64,
    disk_bytes: u64,
}

struct Workload {
    project: String,
    package: String,
}

impl Workload {
    fn new(case: &str) -> Self {
        Self {
            project: format!("ubs-e2e:pod-{case}"),
            package: format!("ubs-pod-{case}"),
        }
    }

    fn package_path(&self) -> String {
        format!("/build/{}/standard/x86_64/{}", self.project, self.package)
    }

    async fn prepare(&self, run: &mut Run) -> Result<()> {
        run.login_admin().await?;
        run.reset_projects(&[&self.project]).await?;
        let meta = format!(
            r#"<project name="{}"><title>Pod worker lifecycle</title><description/>
                <person userid="ubs-e2e" role="maintainer"/>
                <person userid="alice" role="maintainer"/>
                <publish><disable/></publish>
                <repository name="standard">
                  <path project="ubs-e2e:base" repository="standard"/><arch>x86_64</arch>
                </repository></project>"#,
            self.project
        );
        run.admin_request(Method::PUT, &format!("/source/{}/_meta", self.project))
            .header("Content-Type", "application/xml")
            .body(meta)
            .send()
            .await?
            .error_for_status()?;
        run.require_worker_policy(&[&self.project]).await
    }

    async fn submit(&self, run: &Run, fixture: &str) -> Result<()> {
        let meta = format!(
            r#"<package name="{}" project="{}"><title>Pod worker lifecycle</title><description/></package>"#,
            self.package, self.project
        );
        run.request(
            Method::PUT,
            &format!("/source/{}/{}/_meta", self.project, self.package),
        )
        .header("Content-Type", "application/xml")
        .body(meta)
        .send()
        .await?
        .error_for_status()?;
        run.osc_args(&["co", &self.project, &self.package], None)
            .await?;
        let wc = run.private.join(&self.project).join(&self.package);
        let spec = format!("{}.spec", self.package);
        fs::write(wc.join(&spec), fixture.replace("@PACKAGE@", &self.package))?;
        run.osc_args(&["add", &spec], Some(&wc)).await?;
        run.osc_args(&["ci", "-m", "Submit Pod lifecycle fixture"], Some(&wc))
            .await?;
        Ok(())
    }

    async fn history(&self, browser: &Browser) -> Result<History> {
        let path = format!(
            "/ui-api/v1/projects/{}/packages/{}/repositories/standard/x86_64/resources",
            self.project, self.package
        );
        Ok(browser
            .request(Method::GET, &path)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn result(&self, run: &Run) -> Result<Option<String>> {
        let text = run
            .get(&format!(
                "/build/{}/_result?repository=standard&arch=x86_64&package={}",
                self.project, self.package
            ))
            .await?;
        let doc = roxmltree::Document::parse(&text)?;
        let mut matches = doc.descendants().filter(|node| {
            node.has_tag_name("status")
                && node.attribute("package") == Some(&self.package)
                && node.parent_element().is_some_and(|result| {
                    result.attribute("project") == Some(&self.project)
                        && result.attribute("repository") == Some("standard")
                        && result.attribute("arch") == Some("x86_64")
                })
        });
        let code = matches.next().and_then(|node| node.attribute("code"));
        ensure!(matches.next().is_none(), "multiple OBS package results");
        Ok(code.map(str::to_owned))
    }

    async fn wait_for_build_script(
        &self,
        run: &mut Run,
        browser: &Browser,
        obs: &mut Observation,
    ) -> Result<String> {
        let end = Instant::now() + run.build_timeout;
        loop {
            run.refresh().await?;
            if let Some(job) = obs.running_job().await? {
                let history = self.history(browser).await?;
                if let Some(current) = history.current
                    && history.builds.is_empty()
                    && job == format!("ubsb-{:x}-{:x}", current.id.job_id, current.id.attempt)
                    && let Ok(log) = run
                        .get(&format!("{}/_log?nostream=1", self.package_path()))
                        .await
                    && log.contains(HOLDING)
                {
                    return Ok(job);
                }
            }
            ensure!(
                Instant::now() < end,
                "fixture did not reach the running build script"
            );
            sleep(run.poll).await;
        }
    }

    async fn wait_for_success(
        &self,
        run: &mut Run,
        browser: &Browser,
        obs: &mut Observation,
    ) -> Result<History> {
        let end = Instant::now() + run.build_timeout;
        loop {
            obs.alive().await?;
            run.refresh().await?;
            if self.result(run).await?.as_deref() == Some("succeeded") {
                let history = self.history(browser).await?;
                if history.current.is_none() && !history.builds.is_empty() {
                    return Ok(history);
                }
            }
            ensure!(
                Instant::now() < end,
                "expected a completed OBS build with attempt telemetry"
            );
            sleep(run.poll).await;
        }
    }

    async fn cancel(
        &self,
        run: &mut Run,
        browser: &Browser,
        obs: &mut Observation,
        job: &str,
    ) -> Result<()> {
        let start = Instant::now();
        run.request(
            Method::POST,
            &format!(
                "/build/{}?cmd=abortbuild&package={}&repository=standard&arch=x86_64",
                self.project, self.package
            ),
        )
        .send()
        .await?
        .error_for_status()?;
        loop {
            obs.alive().await?;
            run.refresh().await?;
            let history = self.history(browser).await?;
            let status = self.result(run).await?;
            assert_no_late_result(&history, status.as_deref())?;
            let removed = obs.settled().await? && companions_gone(run, job).await?;
            let inactive = history.current.is_none()
                && !matches!(
                    status.as_deref(),
                    Some("scheduled" | "building" | "signing")
                );
            let elapsed = start.elapsed();
            ensure!(
                removed && inactive || elapsed < CANCEL_CLEANUP,
                "cancel did not retire Job, Pod, input, ticket and OBS assignment before 120s"
            );
            if elapsed >= CANCEL_OBSERVE {
                return Ok(());
            }
            sleep(run.poll).await;
        }
    }
}

async fn companions_gone(run: &Run, job: &str) -> Result<bool> {
    let cfg = config(run)?;
    let input = format!("configmap/{job}");
    let ticket = format!("secret/{job}");
    let resources = cfg
        .command(
            &[
                "-n",
                &cfg.namespace,
                "get",
                &input,
                &ticket,
                "--ignore-not-found",
                "-o",
                "name",
            ],
            Duration::from_secs(15),
        )
        .await?;
    Ok(resources.is_empty())
}

fn assert_no_late_result(history: &History, status: Option<&str>) -> Result<()> {
    ensure!(
        status != Some("succeeded")
            && !history
                .builds
                .iter()
                .any(|build| build.outcome == "succeeded"),
        "cancelled fixture published a late success"
    );
    Ok(())
}

async fn restart(run: &Run, obs: &mut Observation) -> Result<()> {
    let cfg = config(run)?;
    let before = cfg.deployment().await?;
    let name = format!("deployment/{}", cfg.deployment);
    obs.mark_restart().await?;
    cfg.command(
        &["-n", CONTROL_NS, "rollout", "restart", &name],
        Duration::from_secs(20),
    )
    .await?;
    cfg.command(
        &[
            "-n",
            CONTROL_NS,
            "rollout",
            "status",
            &name,
            "--timeout=100s",
        ],
        Duration::from_secs(110),
    )
    .await?;
    let after = cfg.deployment().await?;
    let generation = |v: &serde_json::Value| v["metadata"]["generation"].as_u64();
    ensure!(
        before["metadata"]["uid"] == after["metadata"]["uid"]
            && generation(&after) > generation(&before)
            && after["status"]["observedGeneration"].as_u64() == generation(&after)
            && before["spec"]["template"]["spec"]["volumes"]
                == after["spec"]["template"]["spec"]["volumes"],
        "controller rollout did not restart the original Deployment with its retained PVC"
    );
    ensure!(
        obs.running_job().await?.is_some(),
        "build did not remain active through controller rollout"
    );
    Ok(())
}

pub(super) async fn match_package_attempts(
    run: &Run,
    step: &str,
    observed: &Outcome,
) -> Result<Option<Value>> {
    let (project, packages): (&str, &[&str]) = match step {
        "pod.rpm.build" => ("ubs-e2e:hello", &["ubs-e2e-hello"]),
        "pod.debian.build" => ("ubs-e2e:debian", &["ubs-support", "ubs-lib", "ubs-app"]),
        "pod.arch.build" => ("ubs-e2e:arch", &["ubs-lib", "ubs-app"]),
        "pod.alpine.build" => ("ubs-e2e:alpine", &["ubs-lib", "ubs-app"]),
        _ => bail!("unexpected fixture format"),
    };
    let browser = Browser::login(run).await?;
    let mut matched = std::collections::BTreeSet::new();
    let mut sizing = None;
    for package in packages {
        let workload = Workload {
            project: project.into(),
            package: (*package).into(),
        };
        let history = workload.history(&browser).await?;
        let [build] = history.builds.as_slice() else {
            bail!("expected one OBS result for {project}/{package}");
        };
        ensure!(
            history.current.is_none() && build.outcome == "succeeded",
            "OBS did not accept exactly one successful attempt for {project}/{package}"
        );
        let limit = observed
            .attempts
            .get(&build.id.key())
            .context("no admitted Pod resources for the OBS package build")?;
        let grant = verify_grant(build, *limit)?;
        ensure!(
            matched.insert(build.id.key()),
            "packages share one OBS attempt"
        );
        if project == "ubs-e2e:debian" {
            let log = run
                .get(&format!("{}/_log?nostream=1", workload.package_path()))
                .await?;
            fs::write(
                run.artifacts.join(format!("debian-{package}-build.log")),
                run.scrub(&log),
            )?;
        }
        if matches!(*package, "ubs-e2e-hello" | "ubs-support") {
            let jobs = grant.jobs;
            ensure!(
                jobs == 2,
                "expected the two-job pool grant for {project}/{package}"
            );
            let expected = if *package == "ubs-e2e-hello" {
                format!("ubs-qa sizing rpm: -j{jobs}")
            } else {
                format!("ubs-qa sizing debian: parallel={jobs}")
            };
            let log = run
                .get(&format!("{}/_log?nostream=1", workload.package_path()))
                .await?;
            ensure!(
                log.lines().any(|line| line.trim() == expected),
                "{project}/{package}: build tool did not apply the reported jobs grant"
            );
            fs::write(
                run.artifacts.join(format!("{step}.parallelism.txt")),
                format!("{expected}\n"),
            )?;
            // The userns runner requires a visible cgroup; Kata can run without one.
            if config(run)?.runtime_class.is_none() {
                let peaks = &build.peaks;
                ensure!(
                    peaks
                        .memory_peak
                        .is_some_and(|bytes| (1..=limit.memory).contains(&bytes))
                        && peaks
                            .disk_peak
                            .is_some_and(|bytes| (1..=limit.work).contains(&bytes))
                        && history.profile.as_ref() == Some(peaks),
                    "{project}/{package}: missing in-budget measured peaks and matching package profile"
                );
                sizing = Some(json!({
                    "package": package,
                    "jobs": jobs,
                    "memory_peak_bytes": peaks.memory_peak,
                    "disk_peak_bytes": peaks.disk_peak,
                }));
            }
        }
    }
    ensure!(
        matched.len() == observed.attempts.len(),
        "successful Kubernetes attempts do not match fixture package results"
    );
    browser.logout().await?;
    Ok(sizing)
}

fn match_history(history: &History, observed: &Outcome, scenario: Scenario) -> Result<()> {
    let [build] = history.builds.as_slice() else {
        bail!("expected exactly one completed attempt for {scenario:?}");
    };
    ensure!(
        observed.attempts.len() == 1,
        "expected one Kubernetes attempt for {scenario:?}"
    );
    let limits = observed
        .attempts
        .get(&build.id.key())
        .context("completed OBS attempt does not match the Job/Pod watch")?;
    verify_grant(build, *limits)?;
    match scenario {
        Scenario::Restart => ensure!(
            history.current.is_none() && build.outcome == "succeeded",
            "original attempt did not commit once"
        ),
        Scenario::Oom => ensure!(
            build.outcome == "failed"
                && build.failure_class.as_deref() == Some("memory_strong")
                && build.oom_kills.is_some_and(|count| count > 0)
                && pressure_settled(history, scenario),
            "OBS did not report a confirmed OOM and exactly one waiting retry"
        ),
        Scenario::Disk => ensure!(
            build.outcome == "failed"
                && build.failure_class.as_deref() == Some("disk_strong")
                && build.oom_kills.unwrap_or_default() == 0
                && pressure_settled(history, scenario),
            "OBS did not record the disk eviction as a final failure without an OOM or retry"
        ),
        _ => bail!("unexpected lifecycle history for {scenario:?}"),
    }
    Ok(())
}

fn verify_grant(build: &Build, limits: Limits) -> Result<&Grant> {
    let grant = build.grant.as_ref().context("missing explicit OBS grant")?;
    ensure!(
        grant.charged.cpu_millis == limits.cpu_request
            && grant.cpu_limit_millis == limits.cpu_limit
            && grant.charged.memory_bytes == limits.memory
            && grant.charged.disk_bytes == limits.work,
        "explicit OBS grant differs from admitted Pod CPU, memory or workspace budget"
    );
    Ok(grant)
}

fn pressure_settled(history: &History, scenario: Scenario) -> bool {
    let [first] = history.builds.as_slice() else {
        return false;
    };
    match scenario {
        Scenario::Oom => history.current.as_ref().is_some_and(|queued| {
            queued.id.key() == first.id.key()
                && queued.state == "scheduled"
                && queued.wait_reason.as_deref() == Some("capacity")
                && queued.grant.is_none()
                && history.resource_retries == Some(1)
        }),
        Scenario::Disk => history.current.is_none() && history.resource_retries == Some(0),
        _ => false,
    }
}

pub(super) async fn run(run: &mut Run, scenario: Scenario) -> Result<()> {
    let label = match scenario {
        Scenario::Restart => "restart",
        Scenario::Cancel => "cancel",
        Scenario::Oom => "oom",
        Scenario::Disk => "disk",
        Scenario::Success(_) => bail!("package success is not a lifecycle fixture"),
    };
    let browser = Browser::login(run).await?;
    let work = Workload::new(label);
    work.prepare(run).await?;
    let mut observation = Observation::start(config(run)?).await?;
    let history = match scenario {
        Scenario::Cancel | Scenario::Restart => {
            work.submit(run, FIXTURE).await?;
            let job = work
                .wait_for_build_script(run, &browser, &mut observation)
                .await?;
            if matches!(scenario, Scenario::Cancel) {
                work.cancel(run, &browser, &mut observation, &job).await?;
                None
            } else {
                restart(run, &mut observation).await?;
                Some(
                    work.wait_for_success(run, &browser, &mut observation)
                        .await?,
                )
            }
        }
        Scenario::Oom | Scenario::Disk => {
            work.submit(run, &PRESSURE_FIXTURE.replace("@CASE@", label))
                .await?;
            let end = Instant::now() + run.build_timeout;
            loop {
                observation.alive().await?;
                run.refresh().await?;
                let history = work.history(&browser).await?;
                ensure!(
                    history.builds.len() <= 1,
                    "an unexpected resource retry ran"
                );
                if pressure_settled(&history, scenario)
                    && (!matches!(scenario, Scenario::Disk)
                        || work.result(run).await?.as_deref() == Some("failed"))
                {
                    break Some(history);
                }
                ensure!(
                    Instant::now() < end,
                    "{scenario:?} did not reach the expected retry state"
                );
                sleep(run.poll).await;
            }
        }
        Scenario::Success(_) => unreachable!(),
    };
    let observed = observation.finish(scenario, run.poll).await?;
    if let Some(history) = &history {
        match_history(history, &observed, scenario)?;
    }
    browser.logout().await?;
    let mut summary =
        json!({"kubernetes": observed.summary, "obs_attempt_count": observed.attempts.len()});
    if let Some(retries) = history.as_ref().and_then(|h| h.resource_retries) {
        summary["resource_retries"] = json!(retries);
    }
    if matches!(scenario, Scenario::Oom)
        && let Some([build]) = history.as_ref().map(|h| h.builds.as_slice())
    {
        summary["oom_kills"] = json!(build.oom_kills);
        summary["retry_wait_reason"] = json!("capacity");
    }
    if label == "cancel" {
        summary["late_success"] = json!(false);
        summary["observation_seconds"] = json!(CANCEL_OBSERVE.as_secs());
    }
    save(run, &summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_rejects_both_visible_and_historical_late_success() -> Result<()> {
        let empty = serde_json::from_value(json!({"current": null, "builds": []}))?;
        assert!(assert_no_late_result(&empty, Some("succeeded")).is_err());
        assert_no_late_result(&empty, Some("disabled"))?;
        let historical = serde_json::from_value(json!({"current": null, "builds": [
            {"job_id": 8, "attempt": 1, "outcome": "succeeded"}
        ]}))?;
        assert!(assert_no_late_result(&historical, None).is_err());
        Ok(())
    }

    #[test]
    fn oom_retry_must_wait_for_capacity_without_another_grant() -> Result<()> {
        let mut value = json!({
            "current": {"job_id": 8, "attempt": 1, "state": "scheduled",
                        "wait_reason": "capacity", "grant": null},
            "resource_retries": 1,
            "builds": [{"job_id": 8, "attempt": 1, "outcome": "failed"}],
        });
        let history = serde_json::from_value(value.clone())?;
        assert!(pressure_settled(&history, Scenario::Oom));
        assert!(!pressure_settled(&history, Scenario::Disk));

        value["current"] = json!({"job_id": 8, "attempt": 2, "state": "building"});
        let history = serde_json::from_value(value)?;
        assert!(!pressure_settled(&history, Scenario::Oom));
        Ok(())
    }
}
