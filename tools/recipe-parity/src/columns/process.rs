// SPDX-License-Identifier: Apache-2.0

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    path::Path,
    process::{Command, Output, Stdio},
};

use anyhow::{Context, Result, ensure};

pub(super) struct Process {
    pub(super) program: OsString,
    args: Vec<OsString>,
}

impl Process {
    pub(super) fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
        }
    }

    pub(super) fn arg(mut self, value: impl AsRef<OsStr>) -> Self {
        self.args.push(value.as_ref().to_owned());
        self
    }

    pub(super) fn args(mut self, values: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args
            .extend(values.into_iter().map(|s| s.as_ref().to_owned()));
        self
    }

    fn command(&self, seconds: usize) -> Command {
        // A process group is essential for Cargo and parsers that start children.
        let mut command = Command::new("timeout");
        command
            .args(["--verbose", "--kill-after=5s", "--"])
            .arg(seconds.to_string())
            .arg(&self.program)
            .args(&self.args)
            .env("LC_ALL", "C");
        command
    }

    pub(super) fn capture(&self, seconds: usize, stdin: Option<File>) -> Result<Output> {
        self.command(seconds)
            .stdin(stdin.map_or_else(Stdio::null, Stdio::from))
            .output()
            .with_context(|| format!("start {:?} {:?}", self.program, self.args))
    }

    pub(super) fn logged(&self, seconds: usize, log: &Path) -> Result<()> {
        let stdout = File::create(log).with_context(|| format!("create {}", log.display()))?;
        let stderr = stdout.try_clone()?;
        let status = self
            .command(seconds)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .status()
            .with_context(|| format!("start {:?} {:?}", self.program, self.args))?;
        ensure!(
            status.success(),
            "{:?} exited with {status}; see {}",
            self.program,
            log.display()
        );
        Ok(())
    }

    pub(super) fn to_file(&self, seconds: usize, out: &Path, log: &Path) -> Result<()> {
        let status = self
            .command(seconds)
            .stdin(Stdio::null())
            .stdout(File::create(out)?)
            .stderr(File::create(log)?)
            .status()
            .with_context(|| format!("start {:?} {:?}", self.program, self.args))?;
        ensure!(
            status.success(),
            "{:?} exited with {status}; see {}",
            self.program,
            log.display()
        );
        Ok(())
    }

    pub(super) fn text(&self, seconds: usize) -> Result<String> {
        let output = self.capture(seconds, None)?;
        ensure!(
            output.status.success(),
            "{:?} {:?} exited with {}: {}",
            self.program,
            self.args,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }
}

pub(crate) fn timed_out(output: &Output) -> bool {
    output.status.code() == Some(124)
        || (!output.status.success()
            && output
                .stderr
                .split(|&byte| byte == b'\n')
                .any(|line| line.starts_with(b"timeout: sending signal ")))
}

pub(super) fn try_archive(
    git: &Path,
    revision: &str,
    subdir: Option<&str>,
    dest: &Path,
    scratch: &Path,
    log: &Path,
) -> Result<()> {
    if dest.is_dir() {
        return Ok(());
    }
    // Staging must share a filesystem with the installed tree, even when
    // --out is on another mount.
    let staging = dest
        .parent()
        .context("missing archive parent directory")?
        .join(
            scratch
                .file_name()
                .context("missing session directory name")?,
        );
    let tar = scratch.join("source.tar");
    fs::create_dir(&staging)?;
    let mut command = Process::new("git")
        .arg("-C")
        .arg(git)
        .args(["archive", "--format=tar"])
        .arg("--output")
        .arg(&tar)
        .arg(revision);
    if let Some(subdir) = subdir {
        command = command.arg(subdir);
    }
    command.logged(120, log)?;
    Process::new("tar")
        .arg("-xf")
        .arg(&tar)
        .arg("-C")
        .arg(&staging)
        .logged(120, log)?;
    let source = subdir.map_or_else(|| staging.clone(), |subdir| staging.join(subdir));
    if let Err(error) = fs::rename(source, dest)
        && !dest.is_dir()
    {
        return Err(error).with_context(|| format!("install {}", dest.display()));
    }
    fs::remove_file(tar)?;
    if staging.is_dir() {
        fs::remove_dir_all(staging)?;
    }
    Ok(())
}
