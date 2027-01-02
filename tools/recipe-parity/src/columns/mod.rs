// SPDX-License-Identifier: Apache-2.0

mod process;

use std::{
    env, fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::Output,
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::{cache, run::Settings};
use process::{Process, try_archive};

pub(crate) use process::timed_out;

const ORACLE: &str = "tools/recipe-parity/oracle";
const HISTORICAL_ORACLE: &str = "crates/ubs-buildrecipe/oracle";
const LEGACY: &str = "crates/ubs-buildrecipe";
const BUILD_SECONDS: usize = 1800;
static NEXT: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Session {
    pub(crate) revision: String,
    pub(crate) dir: PathBuf,
    repo: PathBuf,
    shared: PathBuf,
    legacy_source: PathBuf,
    legacy_tree: String,
    legacy: PathBuf,
    pub(crate) legacy_identity: String,
    pub(crate) recipe: Option<PathBuf>,
}

pub(crate) struct Obs {
    pub(crate) tree: String,
    runtime: std::ffi::OsString,
    image: String,
}

fn git(repo: &Path) -> Process {
    Process::new("git").arg("-C").arg(repo)
}

fn build(
    source: &Path,
    target: &Path,
    log: &Path,
    crate_name: &str,
    example: &str,
) -> Result<PathBuf> {
    Process::new("cargo")
        .args(["build", "--locked", "--manifest-path"])
        .arg(source.join("Cargo.toml"))
        .args(["-p", crate_name, "--example", example, "--target-dir"])
        .arg(target)
        .logged(BUILD_SECONDS, log)?;
    Ok(target.join("debug/examples").join(example))
}

impl Session {
    pub(crate) fn new(settings: &Settings<'_>) -> Result<Self> {
        let repo = settings.repo;
        let revision = git(repo)
            .args(["rev-parse", "--verify", "--end-of-options"])
            .arg(format!("{}^{{commit}}", settings.revision))
            .text(30)?;
        let shared = repo.join("target/recipe-parity");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let dir = settings
            .out
            .join(format!("work-{}-{nanos}", std::process::id()));
        fs::create_dir(&dir)?;
        let legacy_tree = git(repo)
            .args(["rev-parse", "--verify", &format!("{revision}:{LEGACY}")])
            .text(30)?;
        let working = repo.join(LEGACY).join("examples/recipe-dump.rs").is_file();
        let legacy_source = if working {
            repo.to_path_buf()
        } else {
            let archives = shared.join("legacy-src");
            fs::create_dir_all(&archives)?;
            let source = archives.join(&revision);
            try_archive(
                repo,
                &revision,
                None,
                &source,
                &dir,
                &dir.join("legacy-archive.log"),
            )?;
            source
        };
        let legacy_target = shared.join(if working {
            "legacy-worktree"
        } else {
            "legacy-archive"
        });
        let legacy = build(
            &legacy_source,
            &legacy_target,
            &dir.join("legacy-build.log"),
            "ubs-buildrecipe",
            "recipe-dump",
        )?;
        let legacy_identity = format!(
            "{legacy_tree}:{}:{}",
            cache::digest_file(&legacy_source.join("Cargo.lock"))?,
            // Working tree changes and build flags must invalidate timing as well as outputs.
            cache::digest_file(&legacy)?,
        );
        let recipe = repo
            .join("crates/ubs-recipe/Cargo.toml")
            .is_file()
            .then(|| {
                build(
                    repo,
                    &shared.join("recipe-worktree"),
                    &dir.join("recipe-build.log"),
                    "ubs-recipe",
                    "recipe-dump",
                )
            })
            .transpose()?;
        Ok(Self {
            revision,
            dir,
            repo: repo.to_path_buf(),
            shared,
            legacy_source,
            legacy_tree,
            legacy,
            legacy_identity,
            recipe,
        })
    }

    pub(crate) fn legacy(&self) -> &Path {
        &self.legacy
    }

    pub(crate) fn obs(&self) -> Result<Obs> {
        let tree_id = |path| {
            git(&self.repo)
                .args([
                    "rev-parse",
                    "--verify",
                    &format!("{}:{path}", self.revision),
                ])
                .text(30)
        };
        let (path, tree) = match tree_id(ORACLE) {
            Ok(tree) => (ORACLE, tree),
            Err(_) => (HISTORICAL_ORACLE, tree_id(HISTORICAL_ORACLE)?),
        };
        let contexts = self.shared.join("oracle-ctx");
        fs::create_dir_all(&contexts)?;
        let context = contexts.join(&tree);
        try_archive(
            &self.repo,
            &self.revision,
            Some(path),
            &context,
            &self.dir,
            &self.dir.join("oracle-archive.log"),
        )?;
        let runtime = env::var_os("CONTAINER_RUNTIME").unwrap_or_else(|| {
            if Process::new("docker").arg("--version").text(15).is_ok() {
                "docker".into()
            } else {
                "podman".into()
            }
        });
        let iid = self.dir.join("oracle.iid");
        Process::new(&runtime)
            .args(["build", "--iidfile"])
            .arg(&iid)
            .arg("--file")
            .arg(context.join("Containerfile"))
            .arg(context)
            .logged(BUILD_SECONDS, &self.dir.join("oracle-build.log"))?;
        let image = fs::read_to_string(&iid)?;
        let image = image.trim();
        let digest = image.strip_prefix("sha256:").unwrap_or(image);
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "{} does not contain a valid image ID",
            iid.display()
        );
        Ok(Obs {
            tree,
            runtime,
            image: image.to_owned(),
        })
    }

    pub(crate) fn generate(&self, count: usize, seed: u64, out: &Path) -> Result<()> {
        let binary = build(
            &self.legacy_source,
            &self.shared.join("generator").join(&self.legacy_tree),
            &self.dir.join("generator-build.log"),
            "ubs-buildrecipe",
            "recipe-gen-diff",
        )?;
        Process::new(binary)
            .arg("--emit-cases")
            .arg(out)
            .args(["--seed", &seed.to_string(), "--cases", &count.to_string()])
            .logged(120, &self.dir.join("generator.log"))
    }
}

impl Obs {
    fn command(&self, cid: &Path, mode: &str) -> Process {
        Process::new(&self.runtime)
            .args([
                "run",
                "--rm",
                "--pull=never",
                "-i",
                "--network=none",
                "--read-only",
            ])
            .args([
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--pids-limit=32",
            ])
            .args([
                "--memory=1024m",
                "--cpus=1",
                "--user=65534:65534",
                "--sig-proxy=true",
            ])
            .arg("--cidfile")
            .arg(cid)
            .arg(&self.image)
            .arg(mode)
    }

    fn cleanup(&self, cid: &Path) {
        if let Ok(id) = fs::read_to_string(cid) {
            let _ = Process::new(&self.runtime)
                .args(["rm", "-f", id.trim()])
                .text(15);
        }
    }
}

pub(crate) enum Runner<'a> {
    Obs(&'a Obs),
    Native(&'a Path),
}

impl Runner<'_> {
    pub(crate) fn execute<'a>(
        &self,
        mode: &str,
        requests: impl IntoIterator<Item = &'a Value>,
        dir: &Path,
        timeout: usize,
    ) -> Result<Output> {
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let input_path = dir.join(format!("parser-{index}.in"));
        let cid = dir.join(format!("parser-{index}.cid"));
        {
            let mut input = BufWriter::new(fs::File::create(&input_path)?);
            for request in requests {
                serde_json::to_writer(&mut input, request)?;
                input.write_all(b"\n")?;
            }
            input.flush()?;
        }
        let input = fs::File::open(&input_path)?;
        fs::remove_file(input_path)?;
        let command = match self {
            Self::Obs(obs) => obs.command(&cid, mode),
            Self::Native(binary) => Process::new(binary).arg(mode),
        };
        let result = command.capture(timeout, Some(input));
        if let Self::Obs(obs) = self {
            if !result.as_ref().is_ok_and(|output| output.status.success()) {
                obs.cleanup(&cid);
            }
            if cid.is_file() {
                fs::remove_file(cid)?;
            }
        }
        if let Ok(output) = &result
            && !output.stderr.is_empty()
        {
            let log = dir.join(format!("parser-{index}.log"));
            fs::write(&log, &output.stderr).with_context(|| format!("write {}", log.display()))?;
        }
        result
    }
}

pub(crate) fn prepare(
    script: &Path,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    stdout: &Path,
    log: &Path,
) -> Result<()> {
    // Dataset tools apply their own network deadlines and checkpointing. The
    // parser wall-clock limit does not cover downloads.
    Process::new("python3")
        .arg("-B")
        .arg(script)
        .args(args)
        .to_file(24 * 3600, stdout, log)
}
