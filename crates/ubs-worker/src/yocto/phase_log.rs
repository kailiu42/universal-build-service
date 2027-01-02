use std::{fs::File, io::Write as _, os::unix::fs::MetadataExt as _, path::Path};

use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use ubs_builder::log_phase::{Label, Phase, Span};

pub(crate) struct PhaseLog<'a> {
    root: &'a Path,
    limit: u64,
    span: Option<Span>,
    start: Start,
}

enum Start {
    Pending(String),
    Written,
    Omitted,
}

impl<'a> PhaseLog<'a> {
    pub(crate) fn start(
        root: &'a Path,
        limit: u64,
        phase: Phase,
        provider: &'static str,
        message: &'static str,
    ) -> Self {
        let mut log = Self::deferred(root, limit, phase, provider, message);
        if let Start::Pending(record) = &log.start
            && append(log.root, log.limit, record).ok() == Some(record.len() as u64)
        {
            log.start = Start::Written;
        } else {
            log.start = Start::Omitted;
        }
        log
    }

    /// Buffer the first record until the caller knows its actual log budget.
    pub(super) fn deferred(
        root: &'a Path,
        limit: u64,
        phase: Phase,
        provider: &'static str,
        message: &'static str,
    ) -> Self {
        let (span, start) = Label {
            phase,
            source: "ubs-worker",
            format: "yocto",
            provider: Some(provider),
            command: None,
            message,
        }
        .start();
        Self {
            root,
            limit,
            span: Some(span),
            start: Start::Pending(start),
        }
    }

    /// Return the bytes appended so an already-open stream can charge them.
    pub(crate) fn finish(mut self, ok: bool) -> u64 {
        self.emit_end(ok)
    }

    pub(super) fn finish_bounded(mut self, ok: bool, limit: u64) {
        self.limit = limit;
        self.emit_end(ok);
    }

    fn emit_end(&mut self, ok: bool) -> u64 {
        let Some(span) = self.span.take() else {
            return 0;
        };
        let record = match std::mem::replace(&mut self.start, Start::Omitted) {
            Start::Pending(mut start) => {
                start.push_str(&span.finish(ok, None, None));
                start
            }
            Start::Written => span.finish(ok, None, None),
            Start::Omitted => return 0,
        };
        append(self.root, self.limit, &record).unwrap_or(0)
    }
}

impl Drop for PhaseLog<'_> {
    fn drop(&mut self) {
        self.emit_end(false);
    }
}

// Only called before or after the provider's own log writers run. The live
// log reader may already hold the inode; never replace it or split a record
// just to fill the byte budget.
fn append(root: &Path, limit: u64, record: &str) -> anyhow::Result<u64> {
    let mut log = File::from(openat2(
        CWD,
        root.join(".build.log"),
        OFlags::WRONLY | OFlags::APPEND | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?);
    let metadata = log.metadata()?;
    if metadata.is_file()
        && metadata.nlink() == 1
        && record.len() as u64 <= limit.saturating_sub(metadata.len())
    {
        return Ok(log.write(record.as_bytes())? as u64);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn failed_preparation_does_not_invent_exit_status() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join(".build.log");
        fs::write(&file, b"staged inputs")?;
        {
            let _phase = PhaseLog::start(
                dir.path(),
                1024,
                Phase::ProviderPrepare,
                "kvm",
                "Start Yocto virtual machine",
            );
        }
        let log = fs::read_to_string(file)?;
        let end = log
            .lines()
            .find(|line| line.starts_with("[ubs-phase] event=end"))
            .expect("failed preparation end record");
        assert!(log.starts_with("staged inputs\n"));
        assert!(log.contains(
            "event=start phase=provider_prepare source=ubs-worker format=yocto provider=kvm"
        ));
        assert!(end.starts_with(
            "[ubs-phase] event=end phase=provider_prepare source=ubs-worker format=yocto provider=kvm status=failed duration_ms="
        ));
        assert!(!end.contains("exit_code="));
        assert!(!end.contains("signal="));
        Ok(())
    }

    #[test]
    fn deferred_input_records_obey_the_final_log_budget() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join(".build.log");
        let existing = b"existing log content";
        fs::write(&file, existing)?;
        PhaseLog::deferred(
            dir.path(),
            1024,
            Phase::InputsFetch,
            "podman",
            "Stage Yocto inputs",
        )
        .finish_bounded(true, existing.len() as u64 + 150);
        assert_eq!(fs::read(file)?.as_slice(), existing);
        Ok(())
    }
}
