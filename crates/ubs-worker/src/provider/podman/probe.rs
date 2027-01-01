//! Rootless Podman startup and image qualification.

use std::{
    collections::HashMap,
    env, fs,
    io::Write as _,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tempfile::TempDir;

const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const PODMAN: &str = "/usr/bin/podman";

pub(super) struct Engine {
    home: PathBuf,
    runtime: PathBuf,
    tooling: TempDir,
    cgroup_parent: Option<String>,
    images: Mutex<HashMap<String, ImageIdentity>>,
}

impl Engine {
    pub(super) fn open() -> Result<Self> {
        let uid = rustix::process::geteuid().as_raw();
        ensure!(uid != 0, "Podman worker cannot run as host root");
        let home = owned_env_dir("HOME", uid, false)?;
        let runtime = owned_env_dir("XDG_RUNTIME_DIR", uid, true)?;
        let tooling = tempfile::Builder::new()
            .prefix("ubs-podman-")
            .tempdir_in(&runtime)?;
        fs::create_dir(tooling.path().join("hooks"))?;
        write_containers_conf(tooling.path())?;
        let cgroup_parent =
            prepare_cgroup_parent(Path::new("/proc/self/cgroup"), Path::new("/sys/fs/cgroup"))?;
        let engine = Self {
            home,
            runtime,
            tooling,
            cgroup_parent,
            images: Mutex::new(HashMap::new()),
        };
        probe_engine(&mut engine.command(true))?;
        Ok(engine)
    }

    pub(super) fn cgroup_parent(&self) -> Option<&str> {
        self.cgroup_parent.as_deref()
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
            .args(["--remote=false", "--hooks-dir"])
            .arg(self.tooling.path().join("hooks"));
        command
    }

    pub(super) fn resolve_image(&self, reference: &str) -> Result<ImageIdentity> {
        self.resolve_image_with(reference, |args, timeout| {
            self.command_for(timeout)
                .args(args)
                .output()
                .context("run Podman image command")
        })
    }

    fn resolve_image_with(
        &self,
        reference: &str,
        podman: impl FnMut(&[&str], Duration) -> Result<Output>,
    ) -> Result<ImageIdentity> {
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
            return Ok(image.clone());
        }
        let image = resolve_image(reference, podman)?;
        images.insert(reference.to_owned(), image.clone());
        Ok(image)
    }
}

fn prepare_cgroup_parent(proc_cgroup: &Path, cgroup_root: &Path) -> Result<Option<String>> {
    let membership = fs::read_to_string(proc_cgroup)
        .with_context(|| format!("read {}", proc_cgroup.display()))?;
    let Some((parent, relative)) = membership.lines().find_map(|line| {
        let parent = line.strip_prefix("0::")?.strip_suffix("/supervisor")?;
        let relative = Path::new(parent).strip_prefix("/").ok()?;
        // Do not follow /../ entries referring to cgroups outside the namespace root.
        (!relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|component| matches!(component, Component::Normal(_))))
        .then_some((parent, relative))
    }) else {
        return Ok(None);
    };

    let control = cgroup_root.join(relative).join("cgroup.subtree_control");
    fs::OpenOptions::new()
        .write(true)
        .open(&control)
        .and_then(|mut file| file.write_all(b"+cpu +memory +pids"))
        .with_context(|| format!("enable cgroup controllers in {}", control.display()))?;
    Ok(Some(parent.to_owned()))
}

fn write_containers_conf(tooling: &Path) -> std::io::Result<()> {
    fs::write(
        tooling.join("containers.conf"),
        "[containers]\n\
         env = []\n\
         volumes = []\n\
         [engine]\n\
         cgroup_manager = \"cgroupfs\"\n\
         events_logger = \"none\"\n",
    )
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

fn probe_engine(command: &mut Command) -> Result<()> {
    capture(command.arg("info"), "probe Podman engine")?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    id: String,
    #[serde(default)]
    digest: String,
    architecture: String,
    os: String,
}

#[derive(Clone)]
pub(super) struct ImageIdentity {
    pub(super) id: String,
    // Locally built images may lack a manifest digest; use the full ID then.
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
    let manifest_digest = if image.digest.is_empty() {
        id.clone()
    } else {
        ensure!(
            image
                .digest
                .strip_prefix("sha256:")
                .is_some_and(super::hex_id),
            "invalid Podman image manifest digest"
        );
        image.digest
    };
    Ok(ImageIdentity {
        id,
        manifest_digest,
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

    #[test]
    fn enables_controllers_in_the_escaped_parent_on_each_open() -> Result<()> {
        let root = tempfile::tempdir()?;
        let membership = root.path().join("self.cgroup");
        let parent = r"/system.slice/ubs\x2dworker.service";
        fs::write(
            &membership,
            format!("7:cpu:/other/supervisor\n0::{parent}/supervisor\n"),
        )?;
        let directory = root.path().join(r"system.slice/ubs\x2dworker.service");
        fs::create_dir_all(&directory)?;
        let control = directory.join("cgroup.subtree_control");

        for _ in 0..2 {
            fs::write(&control, "cpu")?;
            assert_eq!(
                prepare_cgroup_parent(&membership, root.path())?.as_deref(),
                Some(parent)
            );
            assert_eq!(fs::read_to_string(&control)?, "+cpu +memory +pids");
        }
        Ok(())
    }

    #[test]
    fn skips_memberships_without_a_non_root_unified_supervisor_parent() -> Result<()> {
        let root = tempfile::tempdir()?;
        let membership = root.path().join("self.cgroup");
        for entry in [
            "1:cpu:/worker/supervisor",
            "0:cpu:/worker/supervisor",
            "0::/",
            "0::/supervisor",
            "0::/worker",
            "0::/worker/supervisor/child",
            "0::/worker/not-supervisor",
            "0::worker/supervisor",
            "0::/../worker/supervisor",
        ] {
            fs::write(&membership, entry)?;
            assert_eq!(
                prepare_cgroup_parent(&membership, root.path())?,
                None,
                "{entry}"
            );
        }
        Ok(())
    }

    #[test]
    fn reports_missing_membership_path_and_os_error() -> Result<()> {
        let root = tempfile::tempdir()?;
        let membership = root.path().join("self.cgroup");
        let error = prepare_cgroup_parent(&membership, root.path()).unwrap_err();
        assert!(error.to_string().contains(membership.to_str().unwrap()));
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        Ok(())
    }

    #[test]
    fn reports_control_file_errors_without_creating_the_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        let membership = root.path().join("self.cgroup");
        fs::write(&membership, "0::/worker/supervisor\n")?;
        let directory = root.path().join("worker");
        fs::create_dir(&directory)?;
        let control = directory.join("cgroup.subtree_control");

        let error = prepare_cgroup_parent(&membership, root.path()).unwrap_err();
        assert!(error.to_string().contains(control.to_str().unwrap()));
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(!control.exists());

        std::os::unix::fs::symlink("/dev/full", &control)?;
        let error = prepare_cgroup_parent(&membership, root.path()).unwrap_err();
        assert!(error.to_string().contains(control.to_str().unwrap()));
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::StorageFull
        );
        Ok(())
    }

    fn result(status: i32, stdout: Vec<u8>) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(status << 8),
            stdout,
            stderr: Vec::new(),
        }
    }

    fn inspected(id: &str, architecture: &str, os: &str, digest: Option<&str>) -> Output {
        let mut image = serde_json::json!({
            "Id": id,
            "Architecture": architecture,
            "Os": os,
        });
        if let Some(digest) = digest {
            image["Digest"] = serde_json::json!(digest);
        }
        result(0, serde_json::json!([image]).to_string().into_bytes())
    }

    fn local_image(
        id: &str,
        architecture: &str,
        os: &str,
        digest: Option<&str>,
    ) -> Result<ImageIdentity> {
        let tag = "localhost/image:tag";
        resolve_image(tag, |args, _| match args {
            ["image", "exists", "--", name] if *name == tag => Ok(result(0, Vec::new())),
            ["image", "inspect", "--", name] if *name == tag => {
                Ok(inspected(id, architecture, os, digest))
            }
            args => panic!("unexpected local Podman arguments: {args:?}"),
        })
    }

    #[test]
    fn local_images_use_manifest_or_full_id_without_pulling() -> Result<()> {
        let bare_id = "1".repeat(64);
        let id = format!("sha256:{bare_id}");
        let manifest = format!("sha256:{}", "2".repeat(64));
        for (inspected_id, digest, expected_digest) in [
            (bare_id.as_str(), None, id.as_str()),
            (id.as_str(), Some(""), id.as_str()),
            (bare_id.as_str(), Some(manifest.as_str()), manifest.as_str()),
        ] {
            let image = local_image(inspected_id, oci_arch(), "linux", digest)?;
            assert_eq!(image.id, id);
            assert_eq!(image.manifest_digest, expected_digest);
        }
        for digest in ["sha256:123", " ", bare_id.as_str()] {
            let error = local_image(&id, oci_arch(), "linux", Some(digest)).err();
            assert!(error.is_some_and(|e| {
                e.to_string()
                    .contains("invalid Podman image manifest digest")
            }));
        }
        Ok(())
    }

    #[test]
    fn rejects_incomplete_ids_and_wrong_platforms_even_without_a_manifest() {
        let id = "1".repeat(64);
        for (inspect_id, architecture, os, diagnostic) in [
            (
                "sha256:123",
                oci_arch(),
                "linux",
                "did not return a full image ID",
            ),
            (
                id.as_str(),
                "unexpected-architecture",
                "linux",
                "ID or platform does not match",
            ),
            (
                id.as_str(),
                oci_arch(),
                "windows",
                "ID or platform does not match",
            ),
        ] {
            let error = local_image(inspect_id, architecture, os, None).err();
            assert!(error.is_some_and(|e| e.to_string().contains(diagnostic)));
        }
    }

    #[test]
    fn pull_resolves_tags_and_inspects_only_the_returned_id() -> Result<()> {
        let tag = "registry.example/image:tag";
        let bare_id = "1".repeat(64);
        let id = format!("sha256:{bare_id}");
        let other = "2".repeat(64);
        let manifest = format!("sha256:{}", "3".repeat(64));
        let run = |image_id: &str| {
            resolve_image(tag, |args, _| match args {
                ["image", "exists", "--", name] if *name == tag => Ok(result(1, Vec::new())),
                ["pull", "--quiet", "--", name] if *name == tag => {
                    Ok(result(0, format!("{bare_id}\n").into_bytes()))
                }
                ["image", "inspect", "--", name] if *name == id => {
                    Ok(inspected(image_id, oci_arch(), "linux", Some(&manifest)))
                }
                args => panic!("unexpected Podman arguments: {args:?}"),
            })
        };
        let image = run(&bare_id)?;
        assert_eq!(image.id, id);
        assert_eq!(image.manifest_digest, manifest);
        let error = run(&other).err();
        assert!(error.is_some_and(|e| e.to_string().contains("ID or platform does not match")));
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
    fn same_engine_retries_a_failure_then_caches_the_resolved_identity() -> Result<()> {
        let tooling = tempfile::tempdir()?;
        let engine = Engine {
            home: tooling.path().to_path_buf(),
            runtime: tooling.path().to_path_buf(),
            tooling,
            cgroup_parent: None,
            images: Mutex::new(HashMap::new()),
        };
        let tag = "localhost/retry:tag";
        let bare_id = "1".repeat(64);
        let id = format!("sha256:{bare_id}");
        let exists = ["image", "exists", "--", tag];
        let pull = ["pull", "--quiet", "--", tag];
        let inspect = ["image", "inspect", "--", id.as_str()];
        let mut responses = [
            (exists, result(1, Vec::new())),
            (pull, result(125, Vec::new())),
            (exists, result(1, Vec::new())),
            (pull, result(0, format!("{bare_id}\n").into_bytes())),
            (inspect, inspected(&bare_id, oci_arch(), "linux", None)),
        ]
        .into_iter();
        let mut podman = |args: &[&str], _| {
            let (expected, output) = responses
                .next()
                .context("unexpected Podman command after resolution")?;
            assert_eq!(args, expected.as_slice());
            Ok(output)
        };
        let error = engine.resolve_image_with(tag, &mut podman).err();
        assert!(error.is_some_and(|e| e.to_string().contains("pull Podman image")));
        let resolved = engine.resolve_image_with(tag, &mut podman)?;
        let cached = engine.resolve_image_with(tag, &mut podman)?;
        assert_eq!(resolved.id, id);
        assert_eq!(resolved.manifest_digest, resolved.id);
        assert_eq!(cached.id, resolved.id);
        assert_eq!(cached.manifest_digest, resolved.manifest_digest);
        Ok(())
    }

    #[test]
    fn bounded_commands_use_cgroupfs_without_a_user_session() -> Result<()> {
        let tooling = tempfile::tempdir()?;
        write_containers_conf(tooling.path())?;
        let config_path = tooling.path().join("containers.conf");
        let engine = Engine {
            home: tooling.path().to_path_buf(),
            runtime: tooling.path().to_path_buf(),
            tooling,
            cgroup_parent: None,
            images: Mutex::new(HashMap::new()),
        };
        let command = engine.command_until(Instant::now() + Duration::from_secs(8))?;
        let config = command
            .get_envs()
            .find_map(|(key, value)| (key == "CONTAINERS_CONF").then_some(value).flatten())
            .context("missing Podman engine config")?;
        assert_eq!(Path::new(config), config_path);
        let contents = fs::read_to_string(config)?;
        let (_, settings) = contents
            .split_once("[engine]\n")
            .context("missing [engine] section")?;
        assert!(
            settings
                .lines()
                .take_while(|line| !line.starts_with('['))
                .any(|line| line == r#"cgroup_manager = "cgroupfs""#)
        );
        Ok(())
    }

    #[test]
    fn info_accepts_successful_text_or_empty_output_and_reports_failure() -> Result<()> {
        let run = |stdout: &str, stderr: &str, status: &str| {
            probe_engine(timed("/bin/sh").args([
                "-c",
                r#"[ "$#" -eq 4 ] && [ "$4" = info ] || exit 99
                   printf '%s' "$1"
                   printf '%s' "$2" >&2
                   exit "$3""#,
                "test-podman",
                stdout,
                stderr,
                status,
            ]))
        };
        let systemd_info = "host:\n  cgroupManager: systemd\n";
        run(systemd_info, "", "0")?;
        run("", "", "0")?;
        let error = run(systemd_info, "Podman is unavailable\n", "125").unwrap_err();
        let diagnostic = error.to_string();
        assert!(diagnostic.contains("probe Podman engine"));
        assert!(diagnostic.contains("125"));
        assert!(diagnostic.contains("Podman is unavailable"));
        Ok(())
    }
}
