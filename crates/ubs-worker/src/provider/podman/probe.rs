//! Host, image and delegated-cgroup qualification.

use std::{
    collections::HashMap,
    env, fs,
    io::{self, Write as _},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tempfile::TempDir;

const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const PODMAN: &str = "/usr/bin/podman";
const CGROUP: &str = "/sys/fs/cgroup";
const CONTROLLERS: [&str; 3] = ["cpu", "memory", "pids"];

pub(super) struct Engine {
    home: PathBuf,
    runtime: PathBuf,
    tooling: TempDir,
    groups: Delegation,
    images: Mutex<HashMap<String, Result<ImageIdentity>>>,
}

impl Engine {
    pub(super) fn open(owner: &str) -> Result<Self> {
        let uid = rustix::process::geteuid().as_raw();
        ensure!(uid != 0, "Podman worker cannot run as host root");
        let home = owned_env_dir("HOME", uid, false)?;
        let runtime = owned_env_dir("XDG_RUNTIME_DIR", uid, true)?;
        let tooling = tempfile::Builder::new()
            .prefix("ubs-podman-")
            .tempdir_in(&runtime)?;
        fs::create_dir(tooling.path().join("hooks"))?;
        fs::write(
            tooling.path().join("containers.conf"),
            "[containers]\n\
             env = []\n\
             volumes = []\n\
             [engine]\n\
             cgroup_manager = \"cgroupfs\"\n\
             events_logger = \"none\"\n",
        )?;
        let engine = Self {
            home,
            runtime,
            tooling,
            groups: Delegation::open(owner, uid)?,
            images: Mutex::new(HashMap::new()),
        };
        let info = capture(
            engine.command(true).args(["info", "--format=json"]),
            "probe Podman engine",
        )?;
        let info: Info = serde_json::from_slice(&info.stdout)?;
        info.check()?;
        Ok(engine)
    }

    pub(super) fn check_active(&self) -> Result<()> {
        self.groups.check()
    }

    pub(super) fn command(&self, bounded: bool) -> Command {
        self.configure(if bounded {
            timed(PODMAN)
        } else {
            clean(PODMAN)
        })
    }

    pub(super) fn command_until(&self, deadline: Instant) -> Result<Command> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context("Podman startup deadline exceeded")?;
        Ok(self.command_for(remaining.min(Duration::from_secs(8))))
    }

    pub(super) fn command_for(&self, timeout: Duration) -> Command {
        self.configure(timed_for(PODMAN, timeout))
    }

    fn configure(&self, mut command: Command) -> Command {
        command
            .env("HOME", &self.home)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env(
                "CONTAINERS_CONF",
                self.tooling.path().join("containers.conf"),
            )
            .args(["--remote=false", "--cgroup-manager=cgroupfs", "--hooks-dir"])
            .arg(self.tooling.path().join("hooks"));
        command
    }

    pub(super) fn cgroup(&self) -> &str {
        &self.groups.jobs
    }

    pub(super) fn require_dead_cgroup(&self, id: &str) -> Result<()> {
        let leaf = format!("libpod-{id}");
        // Recovery may also remove a container created before the dedicated
        // jobs subgroup existed. Check only this verified container's ID.
        for parent in [&self.groups.jobs, &self.groups.root] {
            let path = group_path(parent).join(&leaf);
            ensure!(
                !path
                    .try_exists()
                    .context("verify Podman cgroup was removed")?,
                "Podman cgroup survived container removal: {}",
                path.display()
            );
        }
        Ok(())
    }

    pub(super) fn require_no_job_cgroups(&self) -> Result<()> {
        require_no_children(&group_path(self.cgroup()))
    }

    pub(super) fn resolve_image(&self, reference: &str) -> Result<ImageIdentity> {
        ensure!(
            !reference.is_empty()
                && !reference
                    .bytes()
                    .any(|c| c.is_ascii_control() || c.is_ascii_whitespace())
                && !reference.contains("://"),
            "invalid Podman image reference"
        );
        let mut images = self
            .images
            .lock()
            .map_err(|_| anyhow::anyhow!("Podman image state poisoned"))?;
        if let Some(image) = images.get(reference) {
            return image
                .as_ref()
                .cloned()
                .map_err(|error| anyhow::anyhow!("{error:#}"));
        }
        let image = resolve_image(reference, |args, timeout| {
            self.command_for(timeout)
                .args(args)
                .output()
                .context("run Podman image command")
        });
        let result = image
            .as_ref()
            .cloned()
            .map_err(|error| anyhow::anyhow!("{error:#}"));
        images.insert(reference.to_owned(), image);
        result
    }
}

fn membership() -> Result<String> {
    let member = fs::read_to_string("/proc/self/cgroup")?;
    let group = member.strip_suffix('\n').unwrap_or(&member);
    let group = group
        .strip_prefix("0::")
        .context("Podman requires unified cgroup v2")?;
    ensure!(
        group.starts_with('/')
            && (group == "/"
                || group[1..]
                    .split('/')
                    .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\n'))),
        "invalid unified cgroup v2 membership"
    );
    Ok(group.to_owned())
}

struct Delegation {
    root: String,
    worker: String,
    jobs: String,
}

impl Delegation {
    fn open(owner: &str, uid: u32) -> Result<Self> {
        let current = membership()?;
        let worker_name = format!("{owner}-worker");
        let jobs_name = format!("{owner}-jobs");
        let root = delegation_root(&current, &worker_name, |group| {
            let path = group_path(group);
            owned_domain(&path, uid)?;
            for name in ["cgroup.procs", "cgroup.subtree_control"] {
                writable_control(&path, name, uid)?;
            }
            require_controllers(&path, "cgroup.controllers")
        })?;
        let worker = format!("{}/{worker_name}", root.trim_end_matches('/'));
        let jobs = format!("{}/{jobs_name}", root.trim_end_matches('/'));
        for group in [&worker, &jobs] {
            let path = group_path(group);
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("create Podman cgroup {}", path.display()));
                }
            }
            owned_domain(&path, uid)?;
        }
        if current != worker {
            write_control(
                &group_path(&worker),
                "cgroup.procs",
                std::process::id().to_string(),
            )?;
        }
        for group in [root, &jobs] {
            write_control(
                &group_path(group),
                "cgroup.subtree_control",
                "+cpu +memory +pids",
            )?;
        }
        let groups = Self {
            root: root.to_owned(),
            worker,
            jobs,
        };
        groups.check()?;
        Ok(groups)
    }

    fn check(&self) -> Result<()> {
        ensure!(
            membership()? == self.worker,
            "Podman worker left its delegated cgroup"
        );
        let uid = rustix::process::geteuid().as_raw();
        for group in [&self.root, &self.jobs] {
            let path = group_path(group);
            owned_domain(&path, uid)?;
            require_controllers(&path, "cgroup.subtree_control")?;
        }
        Ok(())
    }
}

fn delegation_root<'a>(
    current: &'a str,
    worker_name: &str,
    validate: impl Fn(&str) -> Result<()>,
) -> Result<&'a str> {
    // A normal delegation starts in its root. A launcher can also put us
    // in a leaf; never climb past the immediate self-owned parent.
    let path = Path::new(current);
    let parent = path.parent().and_then(Path::to_str);
    if path.file_name().is_some_and(|name| name == worker_name) {
        let parent = parent.context("missing Podman worker cgroup parent")?;
        validate(parent)?;
        return Ok(parent);
    }
    match validate(current) {
        Ok(()) => Ok(current),
        Err(error) => match parent {
            Some(parent) if validate(parent).is_ok() => Ok(parent),
            _ => Err(error).context("Podman needs a writable self-owned cgroup v2 delegation"),
        },
    }
}

fn group_path(group: &str) -> PathBuf {
    Path::new(CGROUP).join(group.trim_start_matches('/'))
}

fn owned_domain(path: &Path, uid: u32) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir()
            && meta.uid() == uid
            && rustix::fs::statfs(path)?.f_type == 0x6367_7270 // CGROUP2_SUPER_MAGIC
            && fs::read_to_string(path.join("cgroup.type"))?.trim() == "domain",
        "not a worker-owned cgroup v2 domain: {}",
        path.display()
    );
    rustix::fs::access(path, rustix::fs::Access::WRITE_OK)
        .with_context(|| format!("unwritable Podman cgroup {}", path.display()))?;
    Ok(())
}

fn writable_control(path: &Path, name: &str, uid: u32) -> Result<()> {
    let control = path.join(name);
    ensure!(
        fs::symlink_metadata(&control)?.uid() == uid,
        "unowned Podman cgroup control {}",
        control.display()
    );
    rustix::fs::access(&control, rustix::fs::Access::WRITE_OK)
        .with_context(|| format!("unwritable Podman cgroup control {}", control.display()))?;
    Ok(())
}

fn write_control(path: &Path, name: &str, value: impl AsRef<[u8]>) -> Result<()> {
    let control = path.join(name);
    fs::OpenOptions::new()
        .write(true)
        .open(&control)
        .and_then(|mut file| file.write_all(value.as_ref()))
        .with_context(|| format!("write delegated cgroup control {}", control.display()))
}

fn require_controllers(path: &Path, name: &str) -> Result<()> {
    let control = path.join(name);
    let controllers = fs::read_to_string(&control)
        .with_context(|| format!("read delegated cgroup control {}", control.display()))?;
    ensure!(
        CONTROLLERS.iter().all(|controller| {
            controllers
                .split_ascii_whitespace()
                .any(|word| word == *controller)
        }),
        "Podman delegation lacks CPU, memory or pids control in {}",
        control.display()
    );
    Ok(())
}

fn require_no_children(jobs: &Path) -> Result<()> {
    for entry in fs::read_dir(jobs)? {
        let entry = entry?;
        ensure!(
            !entry.file_type()?.is_dir(),
            "unexpected surviving cgroup in Podman jobs subtree: {}",
            entry.path().display()
        );
    }
    Ok(())
}

fn owned_env_dir(key: &str, uid: u32, private: bool) -> Result<PathBuf> {
    let path = env::var_os(key)
        .map(PathBuf::from)
        .with_context(|| format!("missing {key}"))?;
    let path = path.canonicalize()?;
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == uid
            && metadata.mode() & (if private { 0o077 } else { 0o022 }) == 0,
        "untrusted Podman {key} directory",
    );
    Ok(path)
}

pub(super) fn clean(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", PATH)
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null());
    command
}

pub(super) fn timed(program: &str) -> Command {
    timed_for(program, Duration::from_secs(8))
}

fn timed_for(program: &str, timeout: Duration) -> Command {
    let mut command = clean("/usr/bin/timeout");
    let milliseconds = timeout.as_millis().max(1);
    let span = format!("{}.{:03}s", milliseconds / 1000, milliseconds % 1000);
    command.args(["--kill-after=1s", &span, program]);
    command
}

pub(super) fn capture(command: &mut Command, operation: &str) -> Result<Output> {
    let output = command.output().with_context(|| operation.to_owned())?;
    checked_output(output, operation)
}

fn checked_output(output: Output, operation: &str) -> Result<Output> {
    ensure!(
        output.status.success(),
        "{operation}: {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim(),
    );
    Ok(output)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    host: Host,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Host {
    cgroup_version: String,
    cgroup_manager: String,
    service_is_remote: bool,
    security: Security,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Security {
    rootless: bool,
    seccomp_enabled: bool,
}

impl Info {
    fn check(&self) -> Result<()> {
        let host = &self.host;
        let security = &host.security;
        ensure!(
            host.cgroup_version == "v2"
                && host.cgroup_manager == "cgroupfs"
                && !host.service_is_remote
                && security.rootless
                && security.seccomp_enabled,
            "Podman must be local and rootless with cgroup v2 and seccomp enabled"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    id: String,
    digest: String,
    architecture: String,
    os: String,
}

#[derive(Clone)]
pub(super) struct ImageIdentity {
    pub(super) id: String,
    pub(super) manifest_digest: String,
}

fn resolve_image(
    reference: &str,
    mut podman: impl FnMut(&[&str], Duration) -> Result<Output>,
) -> Result<ImageIdentity> {
    let inspect_timeout = Duration::from_secs(8);
    let exists = podman(&["image", "exists", "--", reference], inspect_timeout)?;
    let pulled_id = match exists.status.code() {
        Some(0) => None,
        Some(1) => {
            let pulled = checked_output(
                podman(
                    &["pull", "--quiet", "--", reference],
                    Duration::from_secs(600),
                )?,
                "pull Podman image",
            )?;
            // A cold pull returns the local ID. Inspect that image, not the
            // storage tag, which may move independently of this worker.
            Some(image_id(std::str::from_utf8(&pulled.stdout)?.trim())?)
        }
        _ => bail!(
            "check Podman image storage: {}: {}",
            exists.status,
            String::from_utf8_lossy(&exists.stderr).trim()
        ),
    };
    let inspected = checked_output(
        podman(
            &[
                "image",
                "inspect",
                "--",
                pulled_id.as_deref().unwrap_or(reference),
            ],
            inspect_timeout,
        )?,
        "inspect resolved Podman image",
    )?;
    let [image]: [Image; 1] = serde_json::from_slice(&inspected.stdout)?;
    let id = image_id(&image.id)?;
    ensure!(
        pulled_id.is_none_or(|pulled| pulled == id)
            && image.architecture == oci_arch()
            && image.os == "linux",
        "resolved Podman image ID or platform does not match"
    );
    let digest = image
        .digest
        .strip_prefix("sha256:")
        .context("missing Podman image manifest digest")?;
    ensure!(
        super::hex_id(digest),
        "invalid Podman image manifest digest"
    );
    Ok(ImageIdentity {
        id,
        manifest_digest: image.digest,
    })
}

fn image_id(value: &str) -> Result<String> {
    let id = value.strip_prefix("sha256:").unwrap_or(value);
    ensure!(super::hex_id(id), "Podman did not return a full image ID");
    Ok(format!("sha256:{id}"))
}

fn oci_arch() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        arch => arch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt as _;

    fn result(status: i32, stdout: Vec<u8>) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(status << 8),
            stdout,
            stderr: Vec::new(),
        }
    }

    #[test]
    fn pull_resolves_tags_and_inspects_only_the_returned_id() -> Result<()> {
        let tag = "registry.example/image:tag";
        let id = "1".repeat(64);
        let other = "2".repeat(64);
        let manifest = format!("sha256:{}", "3".repeat(64));
        let inspect = |image_id: &str, architecture: &str, digest: &str| -> Result<Output> {
            Ok(result(
                0,
                serde_json::to_vec(&[serde_json::json!({
                    "Id": image_id,
                    "Digest": digest,
                    "Architecture": architecture,
                    "Os": "linux"
                })])?,
            ))
        };
        let run = |image_id: &str, architecture: &str, digest: &str| {
            resolve_image(tag, |args, _| match args {
                ["image", "exists", "--", name] if *name == tag => Ok(result(1, Vec::new())),
                ["pull", "--quiet", "--", name] if *name == tag => {
                    Ok(result(0, format!("{id}\n").into_bytes()))
                }
                ["image", "inspect", "--", name] if *name == format!("sha256:{id}") => {
                    inspect(image_id, architecture, digest)
                }
                ["image", "inspect", "--", name] if *name == tag => {
                    inspect(&other, architecture, digest)
                }
                args => panic!("unexpected Podman arguments: {args:?}"),
            })
        };
        let image = run(&id, oci_arch(), &manifest)?;
        assert_eq!(image.id, format!("sha256:{id}"));
        assert_eq!(image.manifest_digest, manifest);
        assert!(run(&other, oci_arch(), &manifest).is_err());
        assert!(run(&id, "unexpected-platform", &manifest).is_err());
        assert!(run(&id, oci_arch(), "sha256:123").is_err());
        let warm = resolve_image(tag, |args, _| match args {
            ["image", "exists", "--", name] if *name == tag => Ok(result(0, Vec::new())),
            ["image", "inspect", "--", name] if *name == tag => {
                inspect(&other, oci_arch(), &manifest)
            }
            args => panic!("unexpected warm Podman arguments: {args:?}"),
        })?;
        assert_eq!(warm.id, format!("sha256:{other}"));
        Ok(())
    }

    #[test]
    fn does_not_confuse_storage_or_pull_failure_with_a_qualified_image() {
        let reference = "registry.example/unavailable:tag";
        for exists in [1, 125] {
            let resolution = resolve_image(reference, |args, _| match args {
                ["image", "exists", "--", name] if *name == reference => {
                    Ok(result(exists, Vec::new()))
                }
                ["pull", "--quiet", "--", name] if *name == reference && exists == 1 => {
                    Ok(result(125, Vec::new()))
                }
                args => panic!("unexpected Podman arguments: {args:?}"),
            });
            assert!(resolution.is_err());
        }
    }

    #[test]
    fn accepts_a_current_delegation_or_a_custom_leaf_below_it() -> Result<()> {
        let root = "/services/specific-worker";
        let validate = |group: &str| {
            ensure!(
                group == root,
                "not an owned writable delegation with controllers"
            );
            Ok(())
        };
        assert_eq!(delegation_root(root, "ours", validate)?, root);
        assert_eq!(
            delegation_root("/services/specific-worker/custom", "ours", validate)?,
            root
        );
        assert!(delegation_root("/services/undelegated", "ours", validate).is_err());
        Ok(())
    }

    #[test]
    fn checks_rootless_engine_without_host_labeling_info() -> Result<()> {
        let json = r#"{"host":{"cgroupVersion":"v2","cgroupManager":"cgroupfs","serviceIsRemote":false,
            "security":{"rootless":true,"seccompEnabled":true}}}"#;
        let read = |source: &str| serde_json::from_str::<Info>(source);
        read(json)?.check()?;
        assert!(
            read(&json.replace("\"serviceIsRemote\":false", "\"serviceIsRemote\":true"))?
                .check()
                .is_err()
        );
        assert!(
            read(&json.replace("\"seccompEnabled\":true", "\"seccompEnabled\":false"))?
                .check()
                .is_err()
        );
        assert!(
            read(&json.replace("\"rootless\":true", "\"rootless\":false"))?
                .check()
                .is_err()
        );
        assert!(read(&json.replace("\"v2\"", "\"v1\""))?.check().is_err());
        Ok(())
    }

    #[test]
    fn recovery_checks_only_the_jobs_subtree() -> Result<()> {
        let root = tempfile::tempdir()?;
        let jobs = root.path().join("jobs");
        fs::create_dir(&jobs)?;
        fs::create_dir(root.path().join("unrelated"))?;
        fs::write(jobs.join("cgroup.procs"), "")?;
        require_no_children(&jobs)?;
        fs::create_dir(jobs.join("libpod-stale"))?;
        assert!(require_no_children(&jobs).is_err());
        Ok(())
    }
}
