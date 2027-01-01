//! Host, image and delegated-cgroup qualification.

use std::{
    env, fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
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
    cgroup: String,
}

impl Engine {
    pub(super) fn open() -> Result<Self> {
        selinux()?;
        let cgroup = delegated_cgroup()?;
        let uid = rustix::process::geteuid().as_raw();
        ensure!(uid != 0, "Podman worker cannot run as host root");
        let home = owned_env_dir("HOME", uid, false)?;
        let runtime = owned_env_dir("XDG_RUNTIME_DIR", uid, true)?;
        let tooling = tempfile::Builder::new()
            .prefix("ubs-podman-")
            .tempdir_in(&runtime)?;
        fs::create_dir(tooling.path().join("hooks"))?;
        fs::write(tooling.path().join("auth.json"), r#"{"auths":{}}"#)?;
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
            cgroup,
        };
        let info = capture(
            engine.command(true).args(["info", "--format=json"]),
            "probe Podman engine",
        )?;
        let info: Info = serde_json::from_slice(&info.stdout)?;
        info.check()?;
        Ok(engine)
    }

    pub(super) fn check(&self) -> Result<()> {
        selinux()?;
        ensure!(
            delegated_cgroup()? == self.cgroup,
            "Podman cgroup delegation changed"
        );
        Ok(())
    }

    pub(super) fn check_active(&self) -> Result<()> {
        self.check()?;
        let enabled =
            fs::read_to_string(format!("{CGROUP}{}/cgroup.subtree_control", self.cgroup))?;
        ensure!(
            CONTROLLERS.iter().all(|controller| enabled
                .split_ascii_whitespace()
                .any(|word| word == *controller)),
            "active Podman cgroup lost CPU, memory or pids control"
        );
        Ok(())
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
            .env("REGISTRY_AUTH_FILE", self.tooling.path().join("auth.json"))
            .args([
                "--remote=false",
                "--cgroup-manager=cgroupfs",
                "--default-mounts-file=/dev/null",
                "--hooks-dir",
            ])
            .arg(self.tooling.path().join("hooks"));
        command
    }

    pub(super) fn cgroup(&self) -> &str {
        &self.cgroup
    }

    pub(super) fn container_cgroup(&self, id: &str) -> String {
        format!("{}/libpod-{id}", self.cgroup)
    }

    pub(super) fn require_dead_cgroup(&self, id: &str) -> Result<()> {
        let path = format!("{CGROUP}{}", self.container_cgroup(id));
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("verify Podman cgroup was removed"),
            Ok(_) => anyhow::bail!("Podman cgroup survived container removal: {path}"),
        }
    }

    pub(super) fn require_no_job_cgroups(&self) -> Result<()> {
        for entry in fs::read_dir(format!("{CGROUP}{}", self.cgroup))? {
            let entry = entry?;
            ensure!(
                !entry.file_type()?.is_dir() || entry.file_name() == "supervisor",
                "unexpected surviving cgroup in Podman delegation: {}",
                entry.path().display()
            );
        }
        Ok(())
    }

    pub(super) fn inspect_image(&self, reference: &str, expected: &str) -> Result<String> {
        ensure!(digest(expected), "invalid pinned image digest");
        ensure!(
            !reference.is_empty()
                && !reference
                    .bytes()
                    .any(|c| c.is_ascii_control() || c.is_ascii_whitespace())
                && !reference.contains("://"),
            "invalid local Podman image reference"
        );
        let result = capture(
            self.command(true)
                .args(["image", "inspect", "--", reference]),
            "inspect preloaded Podman image",
        )?;
        let [image]: [Image; 1] = serde_json::from_slice(&result.stdout)?;
        image.validate(expected)
    }
}

pub(super) fn selinux() -> Result<()> {
    ensure!(
        fs::read_to_string("/sys/fs/selinux/enforce")
            .context("read host SELinux enforcement")?
            .trim()
            == "1",
        "Podman requires SELinux enforcing on the host",
    );
    Ok(())
}

fn delegated_cgroup() -> Result<String> {
    let member = fs::read_to_string("/proc/self/cgroup")?;
    let cgroup = member
        .trim()
        .strip_prefix("0::/")
        .context("Podman requires unified cgroup v2")?;
    ensure!(
        !cgroup.contains('\n'),
        "unexpected additional cgroup hierarchies"
    );
    let cgroup = Path::new(cgroup);
    ensure!(
        cgroup
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
            && cgroup.file_name().is_some_and(|name| name == "supervisor"),
        "Podman requires a delegated service with DelegateSubgroup=supervisor"
    );
    let parent = cgroup
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .context("missing delegated Podman service cgroup")?;
    let mount = Path::new(CGROUP);
    let path = mount.join(parent);
    ensure!(
        rustix::fs::statfs(&path)?.f_type == 0x6367_7270, // CGROUP2_SUPER_MAGIC
        "not a cgroup v2 filesystem",
    );
    let available = fs::read_to_string(path.join("cgroup.controllers"))?;
    ensure!(
        CONTROLLERS.iter().all(|controller| available
            .split_ascii_whitespace()
            .any(|word| word == *controller)),
        "delegation lacks CPU, memory or pids controller",
    );
    ensure!(
        fs::read_to_string(path.join("cgroup.procs"))?
            .trim()
            .is_empty(),
        "delegated Podman cgroup must have no internal processes",
    );
    rustix::fs::access(&path, rustix::fs::Access::WRITE_OK)
        .context("Podman cgroup delegation is not writable")?;
    Ok(format!("/{}", parent.display()))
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
    ensure!(
        output.status.success(),
        "{operation}: {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim(),
    );
    Ok(output)
}

pub(super) fn digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(super) struct IdRange {
    start: u64,
    end: u64,
}

pub(super) fn mapped_ranges(source: &str, expected: u32, worker: u32) -> Result<Vec<IdRange>> {
    let mut inside_end = 0;
    let mut ranges: Vec<IdRange> = Vec::new();
    let worker = u64::from(worker);
    for line in source.lines() {
        let mut fields = line.split_ascii_whitespace();
        let mut next = || -> Result<u64> {
            Ok(u64::from(
                fields
                    .next()
                    .context("missing ID map field")?
                    .parse::<u32>()?,
            ))
        };
        let (inside, outside, size) = (next()?, next()?, next()?);
        let end = outside + size;
        ensure!(
            fields.next().is_none()
                && inside == inside_end
                && size != 0
                && outside != 0
                && end <= u64::from(u32::MAX)
                && !(outside..end).contains(&worker),
            "automatic Podman namespace has an invalid, host-root or worker ID map",
        );
        ensure!(
            !ranges
                .iter()
                .any(|prior| prior.start < end && outside < prior.end),
            "overlapping IDs in one automatic Podman namespace",
        );
        inside_end += size;
        ranges.push(IdRange {
            start: outside,
            end,
        });
    }
    ensure!(
        inside_end == u64::from(expected),
        "Podman auto namespace did not allocate the full requested ID range"
    );
    Ok(ranges)
}

pub(super) fn disjoint(ranges: &mut [IdRange]) -> Result<()> {
    ranges.sort_unstable_by_key(|range| range.start);
    ensure!(
        ranges.windows(2).all(|pair| pair[0].end <= pair[1].start),
        "concurrent Podman automatic user namespaces share host IDs"
    );
    Ok(())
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
    selinux_enabled: bool,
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
                && security.seccomp_enabled
                && security.selinux_enabled,
            "Podman must be local and rootless with cgroup v2, seccomp and SELinux enabled"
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

impl Image {
    fn validate(self, expected: &str) -> Result<String> {
        let arch = match env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            arch => arch,
        };
        ensure!(
            self.digest == expected && self.architecture == arch && self.os == "linux",
            "preloaded Podman image does not match pinned manifest and host platform"
        );
        let id = if self.id.starts_with("sha256:") {
            self.id
        } else {
            format!("sha256:{}", self.id)
        };
        ensure!(digest(&id), "invalid local Podman image ID");
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_tags_truncated_ids_and_uppercase_pins() {
        assert!(!digest("registry.example/image:tag"));
        assert!(!digest("sha256:1"));
        assert!(!digest(&format!("sha256:{}", "A".repeat(64))));
        assert!(digest(&format!("sha256:{}", "1".repeat(64))));
    }

    #[test]
    fn rejects_remote_and_unconfined_engines() -> Result<()> {
        let json = r#"{"host":{"cgroupVersion":"v2","cgroupManager":"cgroupfs","serviceIsRemote":false,
            "security":{"rootless":true,"seccompEnabled":true,"selinuxEnabled":true}}}"#;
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
        assert!(read(&json.replace("\"v2\"", "\"v1\""))?.check().is_err());
        Ok(())
    }

    #[test]
    fn automatic_namespaces_exclude_worker_and_do_not_overlap() -> Result<()> {
        let mut ranges = mapped_ranges("0 103000 2000", 2000, 1000)?;
        ranges.extend(mapped_ranges(
            "0 100000 1000\n1000 102000 1000",
            2000,
            1000,
        )?);
        assert!(disjoint(&mut ranges).is_ok());
        ranges.extend(mapped_ranges("0 102999 2000", 2000, 1000)?);
        assert!(disjoint(&mut ranges).is_err());
        assert!(mapped_ranges("0 1000 2000", 2000, 1000).is_err());
        assert!(mapped_ranges("0 0 2000", 2000, 1000).is_err());
        assert!(mapped_ranges("0 100000 1999", 2000, 1000).is_err());
        assert!(mapped_ranges("0 100000 1000\n1001 102000 999", 2000, 1000).is_err());
        Ok(())
    }
}
