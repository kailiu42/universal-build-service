// SPDX-License-Identifier: Apache-2.0

//! Non-interactive container execution over the private builder protocol.

use std::{
    fs::File,
    io::Write,
    os::unix::fs::{FileTypeExt as _, MetadataExt as _},
    task::Poll,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::Errno,
};
use ubs_proto::builder::{
    encode_frame,
    v1::{Envelope, IsolationClass, Outcome, build_spec::Identity, envelope::Body},
};

use crate::{
    core::Budget,
    driver::{self, Cancellation, ReapError, RunRequest, RunResult, Transport},
    kvm::Frame,
};

/// Validated inputs to a trusted one-shot container launcher.
#[derive(Debug)]
pub struct ContainerLaunch<'a> {
    /// Exactly `PROFILE_ID BOOTSTRAP_ID BOOTSTRAP_SHA256` for `ubs-builder-runner`.
    pub args: [&'a str; 3],
    /// Frozen file to mount read-only at `/objects`. Do not pass it as an inherited FD.
    pub objects: &'a File,
    /// Hard execution ceilings to apply outside the runner.
    pub budget: Budget,
    /// Validated identifier for the run, not a path or an argument to the runner.
    pub run_id: &'a str,
    /// Latest time to provision the boundary. The driver bounds the Start handshake separately.
    pub deadline: Instant,
}

/// Supervise a non-interactive server build in a fresh OCI isolation boundary.
///
/// `launch` uses a locally trusted tooling image, private stdio pipes, private
/// PID/user/mount/network/cgroup namespaces, `no_new_privs`, and the capability
/// allowlist checked by the runner. Include `CAP_SETFCAP` in the permitted,
/// effective and bounding sets, never in the inheritable or ambient sets.
/// The runner drops it from permitted and effective after dependency install.
/// Mount the image and `/objects` read-only.
/// Mount a fresh, exclusive, hard-capped `/buildroot` with `rw,exec,nosuid,nodev`,
/// private proc and device mounts, and bounded runtime tmpfs mounts. Do not bind
/// `/usr` separately, expose host credentials or mount host staging into the
/// boundary. The launcher owns enforcement of disk and process ceilings.
///
/// `events` runs on the supervision path and must not block. The caller must
/// keep objects immutable and recheck the lease before publishing any result.
///
/// # Errors
/// Rejects invalid input, broken transport, unverified output or failed cleanup.
/// A launch error must reclaim partial resources or return a [`ReapError`].
pub fn execute_container(
    request: RunRequest<'_>,
    launch: impl FnOnce(ContainerLaunch<'_>) -> Result<ContainerConnection>,
    events: impl FnMut(&Body),
) -> Result<RunResult> {
    let entered = Instant::now();
    let profile = request.profile;
    ensure!(
        profile.isolation == IsolationClass::Container,
        "service container requires a container profile"
    );
    let flags = fcntl_getfl(request.objects)?;
    ensure!(
        !flags.contains(OFlags::PATH) && flags.intersection(OFlags::ACCMODE) == OFlags::RDONLY,
        "service container objects must be open read-only"
    );
    driver::execute(
        request,
        |objects, spec| {
            let spec_body = spec.spec();
            ensure!(
                matches!(spec_body.identity, Some(Identity::Server(_))),
                "service container requires a server Start identity"
            );
            let limits = spec_body.limits.as_ref().context("missing build limits")?;
            let deadline = entered
                .checked_add(Duration::from_millis(
                    limits.handshake_timeout_ms.min(limits.wall_timeout_ms),
                ))
                .context("invalid container startup deadline")?;
            ensure!(Instant::now() < deadline, "container startup timed out");
            let digest = hex::encode(profile.bootstrap_sha256);
            let mut connection = launch(ContainerLaunch {
                args: [&profile.id, &profile.bootstrap_id, &digest],
                objects,
                budget: spec.budget(),
                run_id: &spec_body.run_id,
                deadline,
            })?;
            match connection
                .configure()
                .context("configure service container pipes")
            {
                Ok(()) => Ok(connection),
                Err(error) => ReapError::after(Err(error), connection.finish(false)),
            }
        },
        events,
    )
}

/// Private stdin/stdout pipes and ownership of a container's cleanup operation.
pub struct ContainerConnection {
    // Keep the pipes before the callback so an unwinding drop closes them first.
    input: File,
    output: File,
    cleanup: Cleanup,
    frame: Frame,
    scratch: Vec<u8>,
    completed: bool,
}

struct Cleanup(Option<Box<dyn FnOnce(bool) -> Result<()>>>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(reap) = self.0.take() {
            let _ = reap(false);
        }
    }
}

impl std::fmt::Debug for ContainerConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContainerConnection")
            .finish_non_exhaustive()
    }
}

impl ContainerConnection {
    /// Transfer the private child stdin/stdout and a bounded, one-shot reap callback.
    ///
    /// With `true`, confirm successful runner exit and no surviving boundary.
    /// With `false`, stop the runner if needed and confirm destruction. In both
    /// cases, checking only the container client's exit is insufficient.
    /// Return an error if cleanup cannot be confirmed.
    #[must_use]
    pub fn new(input: File, output: File, reap: impl FnOnce(bool) -> Result<()> + 'static) -> Self {
        Self {
            input,
            output,
            cleanup: Cleanup(Some(Box::new(reap))),
            frame: Frame::default(),
            scratch: Vec::new(),
            completed: false,
        }
    }

    pub(crate) const fn pipes(&self) -> (&File, &File) {
        (&self.input, &self.output)
    }

    pub(crate) fn finish(mut self, completed: bool) -> Result<()> {
        let reap = self.cleanup.0.take().context("missing container cleanup")?;
        drop(self);
        reap(completed)
    }

    pub(crate) fn configure(&mut self) -> Result<()> {
        let input = self.input.metadata()?;
        let output = self.output.metadata()?;
        ensure!(
            input.file_type().is_fifo()
                && output.file_type().is_fifo()
                && (input.dev(), input.ino()) != (output.dev(), output.ino()),
            "container runner requires distinct private pipes"
        );
        for (pipe, mode) in [
            (&self.input, OFlags::WRONLY),
            (&self.output, OFlags::RDONLY),
        ] {
            let flags = fcntl_getfl(pipe)?;
            ensure!(
                !flags.contains(OFlags::PATH) && flags.intersection(OFlags::ACCMODE) == mode,
                "incorrect container pipe access mode"
            );
            fcntl_setfl(pipe, flags | OFlags::NONBLOCK)?;
        }
        Ok(())
    }

    pub(crate) fn send_prefix(
        &mut self,
        bytes: &[u8],
        deadline: Instant,
        cancellation: &Cancellation,
    ) -> Result<()> {
        send_bytes(&mut self.input, bytes, deadline, Some(cancellation))
    }
}

impl Transport for ContainerConnection {
    fn send(&mut self, envelope: Envelope, deadline: Instant) -> Result<()> {
        if matches!(envelope.body, Some(Body::Cancel(_))) {
            self.completed = false;
        }
        self.scratch.clear();
        encode_frame(&envelope, &mut self.scratch)?;
        send_bytes(&mut self.input, &self.scratch, deadline, None)
    }

    fn receive(&mut self, deadline: Instant) -> Result<Option<Envelope>> {
        while ready(&self.output, PollFlags::IN, deadline)? {
            if let Poll::Ready(frame) = self.frame.read(&mut self.output)? {
                let frame = frame.context("container disconnected before Finished")?;
                self.completed = matches!(&frame.body, Some(Body::Finished(done))
                    if done.report.as_ref().is_some_and(|report| report.outcome() == Outcome::Success));
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    fn reap(self) -> Result<()> {
        let completed = self.completed;
        self.finish(completed)
    }
}

fn send_bytes(
    file: &mut File,
    mut bytes: &[u8],
    deadline: Instant,
    cancellation: Option<&Cancellation>,
) -> Result<()> {
    while !bytes.is_empty() {
        let now = Instant::now();
        ensure!(now < deadline, "container control send timed out");
        ensure!(
            cancellation.is_none_or(|stop| stop.reason().is_none()),
            "local session canceled"
        );
        let poll_deadline =
            cancellation.map_or(deadline, |_| deadline.min(now + Duration::from_millis(25)));
        if !ready(file, PollFlags::OUT, poll_deadline)? {
            continue;
        }
        match file.write(bytes) {
            Ok(0) => bail!("container control pipe closed"),
            Ok(count) => bytes = &bytes[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error).context("write container control pipe"),
        }
    }
    Ok(())
}

fn ready(file: &File, interest: PollFlags, deadline: Instant) -> Result<bool> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        let timeout =
            Timespec::try_from(remaining).context("invalid container control deadline")?;
        match poll(&mut [PollFd::new(file, interest)], Some(&timeout)) {
            Ok(count) => return Ok(count != 0),
            Err(Errno::INTR) => {}
            Err(error) => return Err(error).context("poll container control pipe"),
        }
    }
}
