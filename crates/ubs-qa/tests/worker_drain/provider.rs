use std::env;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

use crate::wire::{
    AssignJob, ExecutionClass, ExecutionDiskClass, ExecutionOffer, ExecutionProvider,
    ExecutionProviderPolicy, Hello, PackageFormat, ResolveInputsRequest, ResourceGrant,
    ResourceVector,
};

use super::{
    Intake, Lab, POLL, RPC, SERIAL, WIRE_ARCH, Worker, archive, call, clean_project, lease_request,
    package_offer, wire_capacity, wire_hello,
};

const PACKAGE: &str = "provider-probe";
const DISK: u64 = 20 << 30;
const MEMORY: u64 = 8 << 30;
const CPU: u64 = 1_000;

#[derive(Clone, Copy)]
struct Participant {
    name: &'static str,
    sandbox: &'static str,
    provider: ExecutionProvider,
    class: ExecutionClass,
}

impl Participant {
    fn hello(self, pool: &str, id: &str, offers: Vec<ExecutionOffer>) -> Hello {
        let mut hello = wire_hello(id);
        hello.pool = pool.into();
        hello.sandbox = self.sandbox.into();
        hello.provider = self.provider.into();
        hello.execution_class = self.class.into();
        for offer in &offers {
            if !hello.buildarch.contains(&offer.arch) {
                hello.buildarch.push(offer.arch.clone());
            }
        }
        hello.offers = offers;
        hello
    }
}

const PODMAN: Participant = Participant {
    name: "podman",
    sandbox: "podman",
    provider: ExecutionProvider::Podman,
    class: ExecutionClass::Container,
};
const POD: Participant = Participant {
    name: "pod",
    sandbox: "kubernetes",
    provider: ExecutionProvider::Kubernetes,
    class: ExecutionClass::Container,
};
const KATA: Participant = Participant {
    name: "kata",
    sandbox: "kata",
    provider: ExecutionProvider::Kubernetes,
    class: ExecutionClass::Kata,
};
const KVM: Participant = Participant {
    name: "kvm",
    sandbox: "kvm",
    provider: ExecutionProvider::Kvm,
    class: ExecutionClass::Kvm,
};

struct Probe {
    pool: &'static str,
    policy: ExecutionProviderPolicy,
    rejected: &'static [Participant],
    control: Participant,
    decoys: Vec<ExecutionOffer>,
    boot_sha256: Option<String>,
}

impl Probe {
    async fn run(self) -> Result<()> {
        let _serial = SERIAL.lock().await;
        let lab = Lab::open().await?;
        let project = format!("ubs-e2e:qa-drain-{}", Uuid::new_v4().simple());
        let result = self.exercise(&lab, &project).await;
        clean_project(&project, result).await
    }

    async fn exercise(self, lab: &Lab, project: &str) -> Result<()> {
        let policy = match self.policy {
            ExecutionProviderPolicy::K8sKata => "k8s-kata",
            ExecutionProviderPolicy::Kvm => "kvm",
            _ => unreachable!("provider fixture uses an isolated pool"),
        };
        call(&["lifecycle", "project-provider", project, policy, self.pool]).await?;
        call(&["lifecycle", "submit", project, PACKAGE, "fast"]).await?;
        let queued = lab.queued(project, PACKAGE).await?;
        let complete = offer(WIRE_ARCH, PackageFormat::Rpm);
        let rejects = if self.decoys.is_empty() {
            std::slice::from_ref(&complete)
        } else {
            &self.decoys
        };

        for participant in self.rejected {
            let id = format!("{}-{}", self.pool, participant.name);
            let mut worker = lab
                .worker_with_hello(&lab.a, participant.hello(self.pool, &id, rejects.to_vec()))
                .await?;
            worker.ready(1)?;
            let intake = lab.accepting(&worker, true, None).await?;
            check_capacity(&intake, &worker)?;

            // The job was scheduled before Ready. Across several live heartbeat
            // intervals, inspect both the actual stream and authoritative job;
            // a transient claim that never reaches the stream still fails.
            let window = worker.heartbeat_interval * 3;
            let unclaimed = worker
                .while_idle(async {
                    let until = Instant::now() + window;
                    timeout(window + RPC, async {
                        loop {
                            let row = lab
                                .row(project, PACKAGE)
                                .await?
                                .context("scheduled job disappeared")?;
                            row.unclaimed()?;
                            ensure!(
                                row.id == queued.id,
                                "negative probe's scheduled job was replaced"
                            );
                            if Instant::now() >= until {
                                return Ok::<_, anyhow::Error>(row);
                            }
                            sleep(POLL).await;
                        }
                    })
                    .await
                    .context("negative scheduling observation did not complete")?
                })
                .await
                .with_context(|| format!("{id} must not claim {project}/{PACKAGE}"))?;
            let readiness = lab.intake(&worker.id, worker.generation).await?;
            check_capacity(&readiness, &worker)?;
            archive(
                &id,
                "not-assigned",
                json!({
                    "project": project, "pool": self.pool, "policy": policy, "job": unclaimed,
                    "provider": participant.provider.as_str_name(),
                    "execution_class": participant.class.as_str_name(),
                    "offers": format!("{rejects:?}"),
                    "free": readiness.hint.and_then(|hint| hint.free),
                    "observed_ms": window.as_millis(),
                }),
            )
            .await?;
            worker.ready(0)?;
            lab.accepting(&worker, false, None).await?;
        }

        let id = format!("{}-{}-control", self.pool, self.control.name);
        let mut offers = self.decoys;
        offers.push(complete.clone());
        let mut control = lab
            .worker_with_hello(&lab.b, self.control.hello(self.pool, &id, offers))
            .await?;
        control.ready(1)?;
        let job = control.receive_assignment(queued.id.try_into()?).await?;
        let selection = job
            .selection
            .as_ref()
            .context("missing assignment selection")?;
        ensure!(
            selection.provider == i32::from(self.control.provider)
                && selection.execution_class == i32::from(self.control.class)
                && selection.pool == self.pool
                && selection.execution_provider == i32::from(self.policy)
                && selection.offer.as_ref() == Some(&complete)
                && selection.required_features.is_empty(),
            "control did not select the single complete offer under the fixture policy: {selection:?}"
        );
        let expected = ResourceGrant {
            charged: Some(ResourceVector {
                cpu_millis: CPU,
                memory_bytes: MEMORY,
                disk_bytes: DISK,
            }),
            jobs: 1,
            cpu_limit_millis: CPU,
        };
        ensure!(
            job.attempt == 1
                && job.lease_id != 0
                && job.grant.as_ref() == Some(&expected)
                && !job.buildinfo.is_empty()
                && !job.capability_token.is_empty(),
            "control did not receive the original first lease and matching grant: attempt={} lease={} grant={:?}",
            job.attempt,
            job.lease_id,
            job.grant
        );
        control.started(&job)?;
        control.ready(0)?;
        let claimed = lab.building(project, PACKAGE, &control, &job).await?;
        if let Some(boot_sha256) = &self.boot_sha256 {
            check_boot_pin(lab, &job, boot_sha256).await?;
        }
        archive(&id, "assigned", json!({
            "project": project, "pool": self.pool, "policy": policy, "job": claimed,
            "provider": self.control.provider.as_str_name(),
            "execution_class": self.control.class.as_str_name(),
            "offer": { "arch": complete.arch, "workload": "package", "format": "rpm", "fixed_disk_bytes": DISK },
            "grant": { "cpu_millis": CPU, "cpu_limit_millis": CPU, "memory_bytes": MEMORY, "disk_bytes": DISK, "jobs": 1 },
            "boot_sha256": self.boot_sha256,
        })).await?;
        lab.commit(&lab.b, &control, &job).await?;
        lab.row(project, PACKAGE)
            .await?
            .context("control result disappeared")?
            .settled(&job)
    }
}

fn offer(arch: &str, format: PackageFormat) -> ExecutionOffer {
    package_offer(
        arch,
        format,
        ExecutionDiskClass {
            fixed_bytes: DISK,
            dynamic: None,
        },
    )
}

fn check_capacity(intake: &Intake, worker: &Worker) -> Result<()> {
    let expected = wire_capacity(1);
    ensure!(
        intake.confirms(worker, true)
            && intake.heartbeat.as_ref().is_some_and(|doc| doc.accepting)
            && intake
                .hint
                .as_ref()
                .and_then(|hint| hint.free.as_ref())
                .is_some_and(|free| {
                    free.cpu_millis == expected.cpu_millis
                        && free.memory_bytes == expected.memory_bytes
                        && free.disk_bytes == expected.disk_bytes
                }),
        "{} did not keep its positive slot and usable budget: {intake:?}",
        worker.id
    );
    Ok(())
}

async fn check_boot_pin(lab: &Lab, job: &AssignJob, expected: &str) -> Result<()> {
    let request = lease_request(
        ResolveInputsRequest {
            job_id: job.job_id,
            attempt: job.attempt,
        },
        &lab.bearer,
        &job.capability_token,
    )?;
    let inputs = timeout(RPC, lab.b.gateway.clone().resolve_inputs(request))
        .await
        .context("KVM ResolveInputs deadline")?
        .map_err(|status| anyhow::anyhow!("KVM ResolveInputs failed: {}", status.code()))?
        .into_inner();
    let mut boot = inputs
        .binaries
        .iter()
        .filter(|input| input.name == "kernel-ubs");
    ensure!(
        boot.next()
            .is_some_and(|input| input.arch == WIRE_ARCH && input.sha256 == expected)
            && boot.next().is_none(),
        "KVM assignment did not resolve precisely the pinned kernel-ubs RPM"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn vm_policy_rejects_podman_and_normal_pod() -> Result<()> {
    Probe {
        pool: "qa-drain-provider-vm",
        policy: ExecutionProviderPolicy::K8sKata,
        rejected: &[PODMAN, POD],
        control: KATA,
        decoys: Vec::new(),
        boot_sha256: None,
    }
    .run()
    .await
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab and a pinned kernel-ubs RPM"]
async fn kvm_policy_rejects_podman_normal_pod_and_kata() -> Result<()> {
    let sha256 = env::var("UBS_E2E_KVM_BOOT_SHA256").context(
        "KVM positive control requires a pinned kernel-ubs RPM; use current-wire-provider",
    )?;
    ensure!(
        sha256.len() == 64
            && sha256
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "UBS_E2E_KVM_BOOT_SHA256 must be a pinned lowercase SHA-256"
    );
    Probe {
        pool: "qa-drain-provider-kvm",
        policy: ExecutionProviderPolicy::Kvm,
        rejected: &[PODMAN, POD, KATA],
        control: KVM,
        decoys: Vec::new(),
        boot_sha256: Some(sha256),
    }
    .run()
    .await
}

#[tokio::test]
#[ignore = "requires the disposable worker-drain kind lab"]
async fn architecture_and_format_must_match_in_one_offer() -> Result<()> {
    Probe {
        pool: "qa-drain-provider-offer",
        policy: ExecutionProviderPolicy::K8sKata,
        rejected: &[KATA],
        control: KATA,
        decoys: vec![
            offer(WIRE_ARCH, PackageFormat::Deb),
            offer("aarch64", PackageFormat::Rpm),
        ],
        boot_sha256: None,
    }
    .run()
    .await
}
