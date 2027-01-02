use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::time::timeout;

use super::{Run, Scenario, alpine, arch, corpus, debian, p2_source, pod_worker, report::Report};

// Only block consumers of a failed check. In particular, missing build APIs
// must not prevent the Rust CLI or the source HTTP probes from running.
pub(super) const STEPS: &[(&str, &[&str])] = &[
    ("auth.token", &[]),
    ("osc.whois", &["auth.token"]),
    ("base.project", &["osc.whois"]),
    ("base.upload", &["base.project"]),
    ("base.ready", &["base.upload"]),
    ("hello.project", &["base.project"]),
    ("hello.package", &["hello.project"]),
    ("hello.signkey", &["hello.project"]),
    ("osc.checkout-commit", &["hello.package"]),
    ("osc.working-copy", &["osc.checkout-commit"]),
    ("source.readonly", &["osc.checkout-commit"]),
    ("build.wait", &["base.ready", "osc.checkout-commit"]),
    ("build.readonly", &["build.wait"]),
    ("build.log", &["build.wait"]),
    ("build.binaries", &["build.wait"]),
    ("sign.rpm-k", &["build.binaries", "hello.signkey"]),
    ("publish.wait", &["build.wait"]),
    ("publish.repomd-sig", &["publish.wait", "hello.signkey"]),
    ("install.zypper", &["publish.repomd-sig", "sign.rpm-k"]),
    ("install.dnf", &["publish.repomd-sig", "sign.rpm-k"]),
];

const CORPUS_STEPS: Steps = &[
    ("auth.token", &[]),
    ("osc.whois", &["auth.token"]),
    ("corpus.lifecycle", &["osc.whois"]),
];

fn step_timeout(id: &str, build_timeout: Duration, corpus_deadline: Duration) -> Duration {
    match id {
        // Let the inner deadline report the last package status first.
        "build.wait" => build_timeout.saturating_add(Duration::from_secs(60)),
        // The inner deadline reports the stalled phase and runs diagnostics first.
        "corpus.lifecycle" => {
            corpus_deadline.saturating_add(corpus::DIAGNOSE_LIMIT + Duration::from_secs(60))
        }
        // Bound corpus preflight as well so it cannot use the workflow's
        // remaining time for the lifecycle, diagnostics and report writes.
        "auth.token" | "osc.whois" if !corpus_deadline.is_zero() => Duration::from_secs(180),
        "pod.arch.seed" => Duration::from_secs(7200),
        id if id.starts_with("pod.") => build_timeout.saturating_mul(3) + Duration::from_secs(240),
        "arch.build-v1" | "arch.build-v2" | "debian.build-v1" | "debian.build-v2"
        | "alpine.build-v1" | "alpine.build-v2" | "debian.support" | "debian.dsc" => build_timeout
            .saturating_mul(2)
            .saturating_add(Duration::from_secs(120)),
        "p2.rpm" => build_timeout
            .saturating_mul(4)
            .saturating_add(Duration::from_secs(5400)),
        "p2.leap" => build_timeout
            .saturating_mul(3)
            .saturating_add(Duration::from_secs(5400)),
        "p2.clients" => Duration::from_secs(1800),
        "base.upload" | "debian.seed" | "alpine.seed" => Duration::from_secs(1800),
        "arch.seed" => Duration::from_secs(7200),
        "debian.install-v1" | "debian.install-v2" | "debian.restrict" => Duration::from_secs(2100),
        "arch.install-v1" | "arch.install-v2" | "arch.withdraw" | "alpine.install-v1"
        | "alpine.install-v2" | "alpine.withdraw" => Duration::from_secs(1200),
        "publish.wait" => Duration::from_secs(600),
        _ => Duration::from_secs(900),
    }
}

impl Run {
    pub(super) async fn execute(
        &mut self,
        scenario: Scenario,
        lane: Option<corpus::Lane>,
    ) -> Result<ExitCode> {
        let mut report = Report::new(lane);
        let steps = match scenario {
            Scenario::Rpm => STEPS,
            Scenario::Arch => arch::STEPS,
            Scenario::Debian => debian::STEPS,
            Scenario::Alpine => alpine::STEPS,
            Scenario::Corpus => CORPUS_STEPS,
            Scenario::Sizing => pod_worker::SIZING_STEPS,
            Scenario::P2Source => p2_source::STEPS,
            Scenario::P2Search => p2_source::SEARCH_STEPS,
            Scenario::PodWorker | Scenario::PodWorkerLifecycle | Scenario::PodWorkerVm => {
                pod_worker::STEPS
            }
        };
        let (extra, isolation) = pod_steps(scenario, &mut report);
        for &(id, deps) in steps.iter().chain(extra).chain(isolation) {
            self.step = id;
            if let Some(dep) = deps.iter().find(|dep| !report.passed(dep)) {
                report.skip(id, dep);
            } else {
                println!("Running {id}");
                let result = timeout(
                    step_timeout(id, self.build_timeout, self.corpus_deadline),
                    self.perform(lane),
                )
                .await
                .context("step timed out")
                .and_then(|result| result);
                report.record(
                    id,
                    result.err().map(|error| self.scrub(&format!("{error:#}"))),
                );
            }
            report.write(&self.artifacts, scenario)?;
        }
        if report.failed() {
            match scenario {
                Scenario::Rpm => self.diagnose("ubs-e2e:hello", &["ubs-e2e-hello"]).await?,
                Scenario::Arch => {
                    self.diagnose(arch::PROJECT, &["ubs-lib", "ubs-app"])
                        .await?
                }
                Scenario::Debian => {
                    self.diagnose(debian::PROJECT, &["ubs-support", "ubs-lib", "ubs-app"])
                        .await?
                }
                Scenario::Alpine => {
                    self.diagnose(alpine::PROJECT, &["ubs-lib", "ubs-app"])
                        .await?
                }
                Scenario::Corpus
                | Scenario::Sizing
                | Scenario::P2Source
                | Scenario::P2Search
                | Scenario::PodWorker
                | Scenario::PodWorkerLifecycle
                | Scenario::PodWorkerVm => {}
            }
            return Ok(ExitCode::FAILURE);
        }
        Ok(ExitCode::SUCCESS)
    }

    async fn perform(&mut self, lane: Option<corpus::Lane>) -> Result<()> {
        if self.step == "corpus.lifecycle" {
            return self
                .corpus(lane.context("corpus lifecycle requires --lane")?)
                .await;
        }
        self.refresh().await?;
        match self.step {
            "auth.token" => self.write_osc_config(),
            "osc.whois" => self.whois().await,
            "p2.search" => {
                self.login_admin().await?;
                self.p2_search().await
            }
            "p2.bff" => {
                self.login_admin().await?;
                self.p2_bff().await
            }
            "p2.clients" => {
                self.login_admin().await?;
                self.p2_clients().await
            }
            "p2.policy" => {
                self.login_admin().await?;
                self.p2_policy().await
            }
            "p2.base-project" => {
                self.login_admin().await?;
                self.reset_projects(&["ubs-e2e:base"]).await?;
                self.base_project().await
            }
            "p2.rpm" => {
                self.login_admin().await?;
                self.p2_rpm().await
            }
            "p2.leap" => {
                self.login_admin().await?;
                self.p2_leap().await
            }
            "debian.projects" => self.debian_projects().await,
            "debian.seed" => self.debian_seed().await,
            "debian.dsc" => self.debian_dsc().await,
            "debian.build-v1" => self.debian_build("v1").await,
            "debian.install-v1" => self.debian_install("v1").await,
            "debian.support" => self.debian_build("support").await,
            "debian.build-v2" => self.debian_build("v2").await,
            "debian.install-v2" => self.debian_install("v2").await,
            "debian.restrict" => {
                self.debian_restrict().await?;
                self.debian_install("restricted").await
            }
            "alpine.projects" => self.alpine_projects().await,
            "alpine.seed" => self.alpine_seed().await,
            "alpine.key" => self.alpine_key().await,
            "alpine.explicit-repotype" => self.alpine_explicit_repotype().await,
            "alpine.build-v1" => self.alpine_build(false).await,
            "alpine.install-v1" => self.alpine_install("v1").await,
            "alpine.build-v2" => self.alpine_build(true).await,
            "alpine.install-v2" => self.alpine_install("v2").await,
            "alpine.withdraw" => self.alpine_install("withdrawn").await,
            "arch.projects" => self.arch_projects().await,
            "arch.seed" => self.arch_seed().await,
            "arch.build-v1" => self.arch_build("1.0").await,
            "arch.install-v1" => self.arch_install("v1").await,
            "arch.build-v2" => self.arch_build("2.0").await,
            "arch.install-v2" => self.arch_install("v2").await,
            "arch.withdraw" => self.arch_install("withdrawn").await,
            "base.project" => {
                self.login_admin().await?;
                self.reset_projects(&["ubs-e2e:hello", "ubs-e2e:base"])
                    .await?;
                self.base_project().await
            }
            "base.upload" => self.base_upload().await,
            "base.ready" => self.base_ready().await,
            id if id.starts_with("pod.") => pod_worker::step(self, id).await,
            "hello.project" => {
                self.login_admin().await?;
                self.hello_project().await
            }
            "hello.package" => self.hello_package().await,
            "hello.signkey" => self.signkey().await,
            "osc.checkout-commit" => self.checkout_commit().await,
            "osc.working-copy" => self.working_copy().await,
            "source.readonly" => self.source_readonly().await,
            "build.wait" => self.build_wait().await,
            "build.readonly" => self.build_readonly().await,
            "build.log" => self.build_log().await,
            "build.binaries" => self.build_binaries().await,
            "sign.rpm-k" => self.rpm_k().await,
            "publish.wait" => self.publish_wait().await,
            "publish.repomd-sig" => self.repomd_sig().await,
            "install.zypper" => self.zypper().await,
            "install.dnf" => self.dnf().await,
            _ => unreachable!("unknown step {}", self.step),
        }
    }
}

type Steps = &'static [(&'static str, &'static [&'static str])];

fn pod_steps(scenario: Scenario, report: &mut Report) -> (Steps, Steps) {
    match scenario {
        Scenario::PodWorker | Scenario::PodWorkerVm => {
            (pod_worker::PACKAGE_STEPS, pod_worker::ISOLATION_STEPS)
        }
        Scenario::PodWorkerLifecycle => {
            report.not_run("pod.isolation", "Independent isolation review: UBS-518");
            (pod_worker::PACKAGE_STEPS, &[])
        }
        _ => (&[], &[]),
    }
}

#[test]
fn pod_worker_lifecycle_never_reports_isolation_as_passed() -> Result<()> {
    let mut report = Report::default();
    let (packages, isolation) = pod_steps(Scenario::PodWorkerLifecycle, &mut report);
    assert!(isolation.is_empty());
    assert!(!report.passed("pod.isolation") && !report.failed());
    let directory = tempfile::tempdir()?;
    report.write(directory.path(), Scenario::PodWorkerLifecycle)?;
    let outcome: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.path().join("report.json"))?)?;
    assert_eq!(outcome["steps"][0]["id"], "pod.isolation");
    assert_eq!(outcome["steps"][0]["status"], "not_run");
    let (strict_packages, strict_gate) = pod_steps(Scenario::PodWorker, &mut Report::default());
    assert_eq!(packages, strict_packages);
    assert_eq!(strict_gate, &[("pod.isolation", &["pod.preflight"][..])]);
    let (vm_packages, vm_gate) = pod_steps(Scenario::PodWorkerVm, &mut Report::default());
    assert_eq!(vm_packages, strict_packages);
    assert_eq!(vm_gate, strict_gate);
    Ok(())
}

#[test]
fn build_step_leaves_time_for_timeout_diagnostics() {
    let limit = Duration::from_secs(3600);
    let deadline = Duration::from_secs(5400);
    assert!(step_timeout("build.wait", limit, deadline) > limit);
    let lifecycle = step_timeout("corpus.lifecycle", limit, deadline);
    assert!(lifecycle >= deadline + corpus::DIAGNOSE_LIMIT);
    let preflight =
        step_timeout("auth.token", limit, deadline) + step_timeout("osc.whois", limit, deadline);
    assert!(preflight + lifecycle < deadline + Duration::from_secs(600));
}
