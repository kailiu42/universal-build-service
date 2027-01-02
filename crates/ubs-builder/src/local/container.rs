// SPDX-License-Identifier: Apache-2.0

use std::{path::Path, time::Instant};

use anyhow::{Context, Result};

use crate::{
    container::ContainerConnection,
    driver::{Cancellation, ReapError},
};

use super::{LocalBudget, LocalProfile, LocalStart};

/// Launch parameters for a trusted rootless OCI invocation.
#[derive(Debug)]
pub struct ContainerLaunch<'a> {
    /// Arguments for `ubs-builder-runner`, excluding the executable itself.
    pub args: [String; 5],
    /// Bind at `/buildroot` with exclusive rw,exec,nosuid,nodev and private propagation.
    pub root: &'a Path,
    /// Bind read-only at `/objects` when present. Enter must not mount any objects.
    pub objects: Option<&'a Path>,
    /// Grant `CAP_SETFCAP` in permitted, effective and bounding sets iff true.
    /// Only dependency install sets this. Never grant it in inheritable or ambient sets.
    pub setfcap: bool,
    /// Hard cgroup and root-disk ceilings.
    pub budget: LocalBudget,
    /// Run identifier for naming the isolated container.
    pub run_id: &'a str,
}

/// CLI-side trusted launcher for a rootless OCI container.
pub trait ContainerLauncher {
    /// Start the fixed runner with private pipes, no network and read-only tooling.
    ///
    /// Provide a dedicated PID, user and cgroup namespace, `no_new_privs`, the
    /// profile's exact ID mapping, and cgroup CPU/memory/PID and rootfs limits.
    /// Recreate private `/buildroot/proc`, `/buildroot/dev`, `/buildroot/dev/pts`,
    /// `/buildroot/dev/shm` and `/buildroot/run` mounts. Do not inherit host home,
    /// credentials, agent sockets, or host environment.
    ///
    /// At runner exec, the permitted, effective and bounding sets may contain
    /// only `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `KILL`, `SETGID`, `SETUID` and
    /// `SYS_CHROOT`, plus `SETFCAP` as specified by [`ContainerLaunch::setfcap`].
    /// Leave inheritable and ambient sets empty. Runner preflight checks
    /// capability bounds and the required grant for dependency install.
    ///
    /// # Errors
    /// On failure, reclaim any partial launch or return a [`ReapError`] before
    /// the caller can release its root lock. Startup must be bounded by the
    /// requested handshake timeout.
    fn launch(&mut self, request: ContainerLaunch<'_>) -> Result<ContainerConnection>;
}

#[expect(
    clippy::too_many_arguments,
    reason = "trusted container launch and cleanup inputs"
)]
pub(super) fn launch(
    launcher: &mut dyn ContainerLauncher,
    profile: &LocalProfile,
    budget: LocalBudget,
    start: LocalStart,
    run_id: &str,
    root: &Path,
    objects: Option<&Path>,
    setfcap: bool,
    cancellation: &Cancellation,
) -> Result<ContainerConnection> {
    let deadline = Instant::now() + budget.handshake_timeout.min(budget.wall_timeout);
    let mut connection = launcher.launch(ContainerLaunch {
        args: [
            "--local".into(),
            start.mode.as_str().into(),
            profile.trusted.id.clone(),
            profile.trusted.bootstrap_id.clone(),
            hex::encode(profile.trusted.bootstrap_sha256),
        ],
        root,
        objects,
        setfcap,
        budget,
        run_id,
    })?;
    let setup = connection
        .configure()
        .and_then(|()| connection.send_prefix(&start.encode(), deadline, cancellation))
        .context("start local container runner");
    match setup {
        Ok(()) => Ok(connection),
        Err(error) => ReapError::after(Err(error), connection.finish(false)),
    }
}
