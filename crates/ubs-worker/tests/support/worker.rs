//! A real worker daemon with isolated loopback peers.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;
use tokio::process::{Child, Command};
use ubs_builder::kvm::{
    PROJECT_BOOT_EXTRACTOR_MEMORY_BYTES, PROJECT_BOOT_OVERLAY_MAX_BYTES,
    PROJECT_BOOT_PAIR_MAX_BYTES,
};
use ubs_proto::worker::v1::JobOutcome;

use super::{
    GatewayServer, ProjectServices, Published, StoreServer,
    gateway::Session,
    idp::{CLIENT_ID, Idp, SECRET},
    storage::ReplayInputs,
    tls::Pki,
    within, write_private,
};

pub(super) const MIB: u64 = 1024 * 1024;
const LOG_LIMIT: u64 = 8 * MIB;

pub(super) struct Settings<'a> {
    pub(super) provider: ProviderSettings<'a>,
    pub(super) cache_mib: u64,
}

pub(super) enum ProviderSettings<'a> {
    Kvm(KvmSettings),
    Podman {
        image: &'a str,
        memory_mib: u64,
        disk_mib: u64,
    },
}

pub(super) struct KvmSettings {
    pub(super) memory_mib: u64,
    pub(super) root_mib: u64,
    pub(super) input_mib: u64,
    pub(super) output_mib: u64,
    pub(super) filesystem_mib: u64,
    pub(super) guest_reserved_mib: u64,
    pub(super) max_output_files: u32,
    pub(super) pesign: bool,
}

impl Settings<'_> {
    fn write(
        &self,
        root: &Path,
        pki: &Pki,
        gateway: &str,
        issuer: &str,
        storage: &str,
    ) -> Result<PathBuf> {
        let (memory_capacity, disk_capacity, provider) = match &self.provider {
            ProviderSettings::Kvm(kvm) => {
                let boot_memory = (kvm.input_mib * MIB)
                    .min(PROJECT_BOOT_PAIR_MAX_BYTES + PROJECT_BOOT_OVERLAY_MAX_BYTES + 3)
                    + PROJECT_BOOT_EXTRACTOR_MEMORY_BYTES;
                let overhead = 256;
                let memory_capacity =
                    kvm.memory_mib + kvm.guest_reserved_mib + overhead + boot_memory.div_ceil(MIB);
                let disk_capacity =
                    kvm.root_mib + kvm.input_mib + kvm.output_mib + kvm.filesystem_mib;
                let provider = format!(
                    r#"provider:
  kind: kvm
  kvm:
    vm: {{memory: {memory}MiB, disk: {disk}MiB, overhead: {overhead}MiB}}
    budget:
      input: {input}MiB
      output: {output}MiB
      filesystem: {filesystem}MiB
      guest_reserved: {reserved}MiB
      max_output_files: {max_output_files}
      root_overcommit_ratio: 1
workloads:
  package: {{formats: [rpm], pesign: {pesign}}}"#,
                    pesign = kvm.pesign,
                    memory = kvm.memory_mib,
                    disk = kvm.root_mib,
                    input = kvm.input_mib,
                    output = kvm.output_mib,
                    filesystem = kvm.filesystem_mib,
                    reserved = kvm.guest_reserved_mib,
                    max_output_files = kvm.max_output_files,
                );
                (memory_capacity, disk_capacity, provider)
            }
            ProviderSettings::Podman {
                image,
                memory_mib,
                disk_mib,
            } => (
                *memory_mib,
                *disk_mib,
                format!(
                    r#"provider: {{kind: podman, podman: {{userns_size: 65536}}}}
workloads:
  package: {{formats: [rpm], images: {{rpm: {image}}}}}"#,
                    image = serde_json::to_string(image)?,
                ),
            ),
        };
        fs::write(root.join("ca.pem"), &pki.ca)?;
        fs::write(root.join("client.pem"), &pki.client_cert)?;
        write_private(&root.join("client.key"), &pki.client_key);
        write_private(&root.join("secret"), SECRET);
        let config = root.join("worker.yaml");
        fs::write(
            &config,
            format!(
                r#"
capacity: {{cpu_millis: 1000, memory: {memory_capacity}MiB, disk: {disk_capacity}MiB}}
worker:
  id: integration-worker
  pool: integration
  hostarch: x86_64
  slots: 1
  jobs: 1
  shutdown_grace: 3s
gateway:
  url: "{gateway}"
  ca_file: "{root}/ca.pem"
  cert_file: "{root}/client.pem"
  key_file: "{root}/client.key"
oidc:
  issuer: "{issuer}"
  client_id: "{CLIENT_ID}"
  client_secret_file: "{root}/secret"
  ca_file: "{root}/ca.pem"
storage:
  trusted_origins: ["{storage}"]
  ca_file: "{root}/ca.pem"
build:
  root_dir: "{root}/roots"
  timeout: 20m
  logidlelimit: 5m
  logsizelimit: {LOG_LIMIT}B
  kill_grace: 3s
{provider}
cache:
  dir: "{root}/cache"
  size: {cache}MiB
telemetry:
  listen: "127.0.0.1:0"
"#,
                root = root.display(),
                cache = self.cache_mib,
            ),
        )?;
        Ok(config)
    }
}

pub(super) struct Worker {
    child: Child,
    pub(super) root: TempDir,
    cgroup: Option<PathBuf>,
    diagnose_job: Option<u64>,
    pub(super) gateway: GatewayServer,
    pub(super) storage: StoreServer,
    _idp: Idp,
}

impl Worker {
    pub(super) async fn start(
        inputs: ReplayInputs,
        services: ProjectServices,
        settings: &Settings<'_>,
    ) -> Result<Self> {
        let delegated = match &settings.provider {
            ProviderSettings::Kvm(_) => {
                let delegated = fs::canonicalize(
                    std::env::var_os("UBS_NATIVE_KVM_CGROUP")
                        .context("set UBS_NATIVE_KVM_CGROUP")?,
                )?;
                ensure!(
                    delegated.join("cgroup.type").is_file(),
                    "UBS_NATIVE_KVM_CGROUP must name a dedicated writable cgroup v2 directory"
                );
                Some(delegated)
            }
            ProviderSettings::Podman { .. } => None,
        };
        let pki = Pki::new();
        let storage = StoreServer::start(&pki, Some(inputs)).await;
        let idp = Idp::start(&pki, 1800).await;
        let gateway = GatewayServer::start_with_project_inputs(
            &pki,
            idp.credentials.clone(),
            &storage,
            services,
        )
        .await;
        let root = tempfile::tempdir()?;
        let config = settings.write(
            root.path(),
            &pki,
            &gateway.url,
            &idp.issuer,
            &storage.origin,
        )?;
        let executable = env!("CARGO_BIN_EXE_ubs-worker");
        let validate = Command::new(executable)
            .args(["config", "validate", "--config"])
            .arg(&config)
            .kill_on_drop(true)
            .output()
            .await
            .context("run ubs-worker config validate")?;
        ensure!(
            validate.status.success(),
            "native worker configuration rejected: {}",
            String::from_utf8_lossy(&validate.stderr)
        );
        let stdout = File::create(root.path().join("worker.log"))?;
        let stderr = File::create(root.path().join("worker.err"))?;
        let (mut command, cgroup) = if let Some(delegated) = delegated {
            let cgroup = delegated.join(root.path().file_name().context("unnamed fixture root")?);
            fs::create_dir(&cgroup).with_context(|| format!("create {}", cgroup.display()))?;
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-ec",
                    "printf '%s\\n' \"$$\" > \"$1/cgroup.procs\"; shift; exec \"$@\"",
                    "native-worker",
                ])
                .arg(&cgroup)
                .arg(executable);
            (command, Some(cgroup))
        } else {
            // Podman inherits the delegated supervisor cgroup supplied by systemd.
            (Command::new(executable), None)
        };
        let child = command
            .args(["run", "--config"])
            .arg(config)
            .env("TOKIO_WORKER_THREADS", "2")
            .env("RUST_LOG", "info")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .stdout(stdout)
            .stderr(stderr)
            .kill_on_drop(true)
            .spawn()
            .context("launch ubs-worker")?;
        Ok(Self {
            child,
            root,
            cgroup,
            diagnose_job: None,
            gateway,
            storage,
            _idp: idp,
        })
    }

    pub(super) async fn connect(&mut self) -> Result<Session> {
        tokio::select! {
            session = self.gateway.accept_within(Duration::from_secs(75)) => {
                session.with_context(|| format!("no worker session: {}", self.output()))
            }
            status = self.child.wait() => {
                anyhow::bail!("worker exited before connecting ({status:?}): {}", self.output())
            }
        }
    }

    pub(super) fn output(&self) -> String {
        let read = |name| match fs::read(self.root.path().join(name)) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) => format!("could not read {name}: {error}"),
        };
        format!("{}\n{}", read("worker.log"), read("worker.err"))
    }

    pub(super) fn diagnose_job_on_failure(&mut self, job: u64) {
        self.diagnose_job = Some(job);
    }

    pub(super) fn check_package_publication(
        &self,
        active_lease: (u64, u32, u64, u64),
        artifacts: &[&str],
        check: impl FnOnce(&Published, &[&str]),
    ) {
        let (job, attempt, access, lease) = active_lease;
        assert_eq!(self.gateway.starts(job), 1);
        assert_eq!(self.gateway.begin_count(), 1);
        let mut expected = vec!["_buildenv", "_statistics", "logfile", "meta"];
        expected.extend_from_slice(artifacts);
        expected.sort_unstable();
        assert_eq!(self.storage.staged_names(job, attempt), expected);
        self.gateway.check_publication(job, 1, |calls| {
            let commit = calls[0];
            assert_eq!(commit.request.outcome(), JobOutcome::Succeeded);
            assert_eq!(commit.access_generation, access);
            assert_eq!(commit.capability_generation, lease);
            assert_eq!(
                (commit.request.attempt, commit.request.lease_id),
                (attempt, lease)
            );
            let mut published: Vec<_> = commit
                .request
                .files
                .iter()
                .map(|file| file.name.as_str())
                .collect();
            published.sort_unstable();
            assert_eq!(published, expected);
            check(commit, &expected);
        });
    }

    pub(super) async fn stop(mut self, mut session: Session) -> Result<()> {
        let pid = self.child.id().context("worker has no process ID")?;
        let pid = Pid::from_raw(i32::try_from(pid)?).context("worker process ID is zero")?;
        kill_process(pid, Signal::TERM).context("signal SIGTERM to ubs-worker")?;
        within("worker to close its request stream", async {
            while session.next_or_eof().await.is_some() {}
        })
        .await;
        drop(session);
        let status = within("ubs-worker to exit after draining", self.child.wait()).await?;
        ensure!(
            status.success(),
            "worker did not stop cleanly ({status}): {}",
            self.output()
        );
        if let Some(cgroup) = &self.cgroup {
            for child in fs::read_dir(cgroup)? {
                let child = child?;
                if child.file_type()?.is_dir() {
                    fs::remove_dir(child.path())?;
                }
            }
            fs::remove_dir(cgroup)?;
        }
        self.diagnose_job = None;
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(job) = self.diagnose_job {
            eprintln!(
                "Worker log:\n{}\nBuild log tail:\n{}",
                self.output(),
                self.gateway.live_log_tail(job),
            );
        }
    }
}
