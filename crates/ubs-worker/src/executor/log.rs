use std::{
    fs,
    io::{self, Write as _},
    os::unix::fs::MetadataExt as _,
    path::Path,
};

use anyhow::{Context as _, Result, ensure};
use rustix::fs::{Mode, OFlags, open};
use tokio::{fs::File, io::AsyncWriteExt as _};
use ubs_builder::{
    driver::Cancellation,
    log_phase::{Label, Phase, Span, format_name},
};
use ubs_proto::builder::v1::{Phase as BuilderPhase, RecipeFormat, StopReason, envelope::Body};

use super::BuildPlan;

pub(super) fn open_append(root: &Path) -> Result<fs::File> {
    let flags = OFlags::WRONLY
        | OFlags::APPEND
        | OFlags::CREATE
        | OFlags::CLOEXEC
        | OFlags::NOFOLLOW
        | OFlags::NONBLOCK;
    let fd = open(root.join(".build.log"), flags, Mode::RUSR | Mode::WUSR)
        .context("opening build logfile")?;
    let file = fs::File::from(fd);
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "unsafe build logfile"
    );
    Ok(file)
}

/// Append a worker diagnostic without following links in the logfile path.
pub(crate) async fn note(root: &Path, message: &str) -> Result<()> {
    let mut log = File::from_std(open_append(root)?);
    log.write_all(b"\nubs-worker: ").await?;
    log.write_all(message.as_bytes()).await?;
    log.write_all(b"\n").await?;
    log.flush().await?;
    Ok(())
}

/// Append raw records and flush them before the logfile can be staged.
pub(crate) async fn append_log(root: &Path, bytes: &[u8]) -> Result<()> {
    let mut log = File::from_std(open_append(root)?);
    log.write_all(bytes).await?;
    log.flush().await?;
    Ok(())
}

pub(crate) fn input_fetch(plan: &BuildPlan<'_>, provider: &'static str) -> (Span, String) {
    Label {
        phase: Phase::InputsFetch,
        source: "ubs-worker",
        format: format_name(plan.format()),
        provider: Some(provider),
        command: None,
        message: "Resolve, fetch and stage build inputs",
    }
    .start()
}

pub(super) fn artifacts(format: RecipeFormat, provider: &'static str) -> (Span, String) {
    Label {
        phase: Phase::ArtifactsCollect,
        source: "ubs-worker",
        format: format_name(format),
        provider: Some(provider),
        command: None,
        message: "Verify and stage result files on the worker",
    }
    .start()
}

/// Write provider markers and guest output in order on the supervision path.
pub(super) struct ProviderLog {
    log: fs::File,
    startup: Option<Span>,
    error: Option<io::Error>,
}

impl ProviderLog {
    pub(super) fn start(root: &Path, format: RecipeFormat, provider: &'static str) -> Result<Self> {
        let mut log = open_append(root)?;
        let (startup, line) = Label {
            phase: Phase::ProviderPrepare,
            source: "ubs-worker",
            format: format_name(format),
            provider: Some(provider),
            command: None,
            message: "Start the build provider and wait for the runner",
        }
        .start();
        log.write_all(line.as_bytes())?;
        Ok(Self {
            log,
            startup: Some(startup),
            error: None,
        })
    }

    pub(super) fn record(&mut self, body: &Body, cancellation: &Cancellation) {
        if self.error.is_some() {
            return;
        }
        let result = match body {
            Body::Log(entry) => self.log.write_all(&entry.data),
            // The driver only forwards this after checking protocol order.
            Body::PhaseStarted(event) if event.phase() == BuilderPhase::Prepare => {
                if let Some(span) = self.startup.take() {
                    self.log.write_all(span.finish(true, None, None).as_bytes())
                } else {
                    return;
                }
            }
            _ => return,
        };
        if let Err(error) = result {
            self.error = Some(error);
            cancellation.stop(StopReason::Canceled);
        }
    }

    pub(super) fn finish(mut self) -> io::Result<fs::File> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if let Some(span) = self.startup {
            self.log
                .write_all(span.finish(false, None, None).as_bytes())?;
        }
        Ok(self.log)
    }
}

#[cfg(test)]
mod tests {
    use ubs_proto::builder::v1::{Log, PhaseStarted};

    use super::*;

    #[test]
    fn provider_end_requires_prepare_and_precedes_build_output() -> Result<()> {
        for ready in [false, true] {
            let root = tempfile::tempdir()?;
            let cancellation = Cancellation::default();
            let mut log = ProviderLog::start(root.path(), RecipeFormat::Rpm, "kvm")?;
            log.record(
                &Body::Log(Log {
                    offset: 0,
                    data: b"booting".to_vec(),
                }),
                &cancellation,
            );
            if ready {
                log.record(
                    &Body::PhaseStarted(PhaseStarted {
                        phase: BuilderPhase::Prepare as i32,
                    }),
                    &cancellation,
                );
                log.record(
                    &Body::Log(Log {
                        offset: 7,
                        data: b"building".to_vec(),
                    }),
                    &cancellation,
                );
            }
            log.finish()?;

            let contents = fs::read_to_string(root.path().join(".build.log"))?;
            let start = "[ubs-phase] event=start phase=provider_prepare";
            let end = concat!(
                "[ubs-phase] event=end phase=provider_prepare",
                " source=ubs-worker format=rpm provider=kvm status=",
            );
            assert_eq!(contents.matches(end).count(), 1, "{contents}");
            assert!(contents.contains(start), "{contents}");
            let status = if ready { "ok" } else { "failed" };
            let (before, after) = contents
                .split_once(&format!("{end}{status} "))
                .context("missing provider end status")?;
            assert!(before.ends_with("booting\n"), "{contents}");
            assert_eq!(after.ends_with("building"), ready, "{contents}");
        }
        Ok(())
    }
}
