// SPDX-License-Identifier: Apache-2.0

//! Offline package comparison. The supervisor never opens package inputs: it
//! starts a clean worker, enforces a wall deadline, and publishes one bounded
//! report only after the worker exits successfully. Loss of the output reader
//! cancels the worker; Linux parent-death signalling covers abrupt termination
//! of the supervisor (including SIGINT and SIGTERM).

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("ubs-package-diff requires Linux");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        env,
        ffi::OsStr,
        fs,
        io::{self, BufRead as _, BufReader, Read, Write},
        os::{
            fd::{AsFd, AsRawFd as _},
            unix::{fs::MetadataExt as _, process::ExitStatusExt as _},
        },
        path::Path,
        process::{Child, ChildStdout, Command, ExitCode, ExitStatus, Stdio},
        time::{Duration, Instant},
    };

    use capctl::{Cap, CapSet, CapState, prctl};
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        fs::{Dir, Mode, OFlags, fcntl_setfl, open},
        io::Errno,
        process::{Resource, Rlimit, geteuid, getppid, getrlimit, getuid, setrlimit},
    };
    use ubs_builder::runtime::diagnostic::{Reason, Report, run};

    const CHILD: &str = "--package-diff-worker";
    const WALL_LIMIT: Duration = Duration::from_secs(30);
    const WAIT_TICK: Duration = Duration::from_millis(20);
    const OUTPUT_LIMIT: usize = 16 * 1024;
    const ADDRESS_SPACE: u64 = 256 * 1024 * 1024;

    pub(super) fn main() -> ExitCode {
        let mut args = env::args_os().skip(1);
        let first = args.next();
        if first.as_deref() == Some(OsStr::new(CHILD)) {
            let report = match (args.next(), args.next(), args.next(), args.next()) {
                (Some(parent), Some(left), Some(right), None) => match prepare_worker(&parent) {
                    Ok(()) => run(Path::new(&left), Path::new(&right)),
                    Err(()) => Report::unknown(Reason::Isolation),
                },
                _ => Report::unknown(Reason::Isolation),
            };
            // Terminate directly: Rust's normal main epilogue can manipulate
            // signal state, which the post-pin syscall filter denies.
            std::process::exit(i32::from(emit(&report).is_err()));
        }
        let Some((left, right, limit)) = invocation(first.into_iter().chain(args)) else {
            eprintln!("usage: ubs-package-diff --left MANIFEST --right MANIFEST [--timeout-ms N]");
            return ExitCode::FAILURE;
        };
        let report = supervise(&left, &right, &io::stdout(), limit).unwrap_or_else(Report::unknown);
        if emit(&report).is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    fn invocation(
        mut args: impl Iterator<Item = std::ffi::OsString>,
    ) -> Option<(std::ffi::OsString, std::ffi::OsString, Duration)> {
        let mut left = None;
        let mut right = None;
        let mut timeout = None;
        while let Some(flag) = args.next() {
            let value = args.next()?;
            match flag.to_str()? {
                "--left" if left.is_none() => left = Some(value),
                "--right" if right.is_none() => right = Some(value),
                "--timeout-ms" if timeout.is_none() => {
                    let ms = value.to_str()?.parse().ok().filter(|&n: &u64| n > 0)?;
                    timeout = Some(Duration::from_millis(ms).min(WALL_LIMIT));
                }
                _ => return None,
            }
        }
        Some((left?, right?, timeout.unwrap_or(WALL_LIMIT)))
    }

    fn emit(report: &Report) -> io::Result<()> {
        let mut data = serde_json::to_vec(report)?;
        if data.len() >= OUTPUT_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        data.push(b'\n');
        let mut output = io::stdout().lock();
        output.write_all(&data)?;
        output.flush()
    }

    fn prepare_worker(parent: &OsStr) -> Result<(), ()> {
        let parent: i32 = parent
            .to_str()
            .and_then(|value| value.parse().ok())
            .filter(|pid| *pid > 0)
            .ok_or(())?;
        let parent_matches = || getppid().is_some_and(|pid| pid.as_raw_pid() == parent);
        prctl::set_pdeathsig(Some(libc::SIGKILL)).map_err(|_| ())?;
        if !parent_matches() || env::vars_os().next().is_some() {
            return Err(());
        }
        let own = fs::metadata("/proc/self/exe").map_err(|_| ())?;
        let launcher = fs::metadata(format!("/proc/{parent}/exe")).map_err(|_| ())?;
        if (own.dev(), own.ino()) != (launcher.dev(), launcher.ino()) {
            return Err(());
        }
        other_descriptors(|_| Err(Reason::Isolation)).map_err(|_| ())?;

        if getuid() != geteuid() {
            return Err(());
        }
        if geteuid().is_root() {
            // A privileged invocation may only read inputs accessible to the
            // conventional unprivileged Linux UID/GID, not root-only paths.
            capctl::cap_set_ids(Some(65534), Some(65534), Some(&[])).map_err(|_| ())?;
            // The UID/GID change clears PR_SET_PDEATHSIG.
            prctl::set_pdeathsig(Some(libc::SIGKILL)).map_err(|_| ())?;
        }
        if getuid().is_root() || geteuid().is_root() || !parent_matches() {
            return Err(());
        }
        CapState {
            effective: CapSet::empty(),
            permitted: CapSet::empty(),
            inheritable: CapSet::empty(),
        }
        .set_current()
        .map_err(|_| ())?;
        prctl::set_no_new_privs().map_err(|_| ())?;
        prctl::set_dumpable(false).map_err(|_| ())?;
        for (resource, ceiling) in [
            (Resource::As, ADDRESS_SPACE),
            (Resource::Core, 0),
            (Resource::Fsize, 0),
            (Resource::Nofile, 4096),
            (Resource::Cpu, WALL_LIMIT.as_secs()),
        ] {
            let inherited = getrlimit(resource);
            let maximum = ceiling.min(inherited.maximum.unwrap_or(ceiling));
            let current = maximum.min(inherited.current.unwrap_or(maximum));
            setrlimit(
                resource,
                Rlimit {
                    current: Some(current),
                    maximum: Some(maximum),
                },
            )
            .map_err(|_| ())?;
        }
        Ok(())
    }

    fn other_descriptors(mut check: impl FnMut(i32) -> Result<(), Reason>) -> Result<(), Reason> {
        // Ignore stdio, which the exec replaces, and our own directory stream.
        let isolation = |_| Reason::Isolation;
        let fd = open(
            "/proc/self/fd",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(isolation)?;
        let mut dir = Dir::new(fd).map_err(isolation)?;
        let own_fd = dir.fd().map_err(isolation)?.as_raw_fd();
        for entry in &mut dir {
            let entry = entry.map_err(isolation)?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let fd = name
                .to_str()
                .ok()
                .and_then(|value| value.parse::<i32>().ok())
                .ok_or(Reason::Isolation)?;
            if fd > 2 && fd != own_fd {
                check(fd)?;
            }
        }
        Ok(())
    }

    fn supervise(
        left: &OsStr,
        right: &OsStr,
        downstream: &impl AsFd,
        limit: Duration,
    ) -> Result<Report, Reason> {
        let deadline = Instant::now() + limit;
        // The worker will change UID on a privileged launch. Require the
        // authority to kill it after that change, even under a restricted
        // supervisor capability set.
        if geteuid().is_root()
            && !CapState::get_current()
                .map_err(|_| Reason::Isolation)?
                .effective
                .has(Cap::KILL)
        {
            return Err(Reason::Isolation);
        }
        // No other threads open descriptors in this supervisor. Refuse an
        // unsafe launch rather than passing arbitrary handles through exec.
        other_descriptors(|fd| {
            if Instant::now() >= deadline {
                return Err(Reason::Timeout);
            }
            let info =
                fs::File::open(format!("/proc/self/fdinfo/{fd}")).map_err(|_| Reason::Isolation)?;
            let flags = BufReader::new(info)
                .lines()
                .nth(1)
                .and_then(Result::ok)
                .and_then(|line| u32::from_str_radix(line.strip_prefix("flags:")?.trim(), 8).ok())
                .ok_or(Reason::Isolation)?;
            if (flags & OFlags::CLOEXEC.bits()) == 0 {
                return Err(Reason::Isolation);
            }
            Ok(())
        })?;
        let child = Command::new("/proc/self/exe")
            .arg(CHILD)
            .arg(std::process::id().to_string())
            .arg(left)
            .arg(right)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Reason::Isolation)?;
        let mut worker = Worker(child);
        let mut output = worker.0.stdout.take().ok_or(Reason::WorkerFailed)?;
        let report = collect(&mut worker.0, &mut output, downstream, deadline)?;
        serde_json::from_slice(&report).map_err(|_| Reason::WorkerFailed)
    }

    struct Worker(Child);

    impl Drop for Worker {
        fn drop(&mut self) {
            // std caches the exit status and Child::kill checks it; on an
            // already-reaped child these calls are harmless.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn collect(
        child: &mut Child,
        output: &mut ChildStdout,
        downstream: &impl AsFd,
        deadline: Instant,
    ) -> Result<Vec<u8>, Reason> {
        fcntl_setfl(&*output, OFlags::NONBLOCK).map_err(|_| Reason::Isolation)?;
        let mut report = Vec::new();
        let mut chunk = [0; 4096];
        let mut eof = false;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Reason::Timeout);
            }
            if let Some(status) = child.try_wait().map_err(|_| Reason::WorkerFailed)? {
                check_status(status)?;
                if eof {
                    return Ok(report);
                }
            }
            let timeout =
                Timespec::try_from(remaining.min(WAIT_TICK)).map_err(|_| Reason::WorkerFailed)?;
            let mut fds = [
                PollFd::new(output, PollFlags::IN),
                PollFd::new(downstream, PollFlags::empty()),
            ];
            // After EOF the pipe continuously reports HUP; only wait for
            // cancellation or the next child-status check in that case.
            match poll(&mut fds[usize::from(eof)..], Some(&timeout)) {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(_) => return Err(Reason::WorkerFailed),
            }
            if fds[1]
                .revents()
                .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
            {
                return Err(Reason::Cancelled);
            }
            if !eof && !fds[0].revents().is_empty() {
                match output.read(&mut chunk) {
                    Ok(0) => eof = true,
                    Ok(count) if report.len() + count <= OUTPUT_LIMIT => {
                        report.extend_from_slice(&chunk[..count]);
                    }
                    Ok(_) => return Err(Reason::WorkerFailed),
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(_) => return Err(Reason::WorkerFailed),
                }
            }
        }
    }

    fn check_status(status: ExitStatus) -> Result<(), Reason> {
        if status.success() {
            return Ok(());
        }
        Err(match status.signal() {
            Some(libc::SIGINT | libc::SIGTERM | libc::SIGHUP) => Reason::Cancelled,
            Some(libc::SIGXCPU) => Reason::Timeout,
            Some(libc::SIGSYS) => Reason::Isolation,
            _ => Reason::WorkerFailed,
        })
    }

    #[cfg(test)]
    mod tests {
        use std::os::unix::net::UnixStream;

        use rustix::process::{Pid, WaitOptions, waitpid};

        use super::*;

        #[test]
        fn downstream_close_kills_and_reaps_worker() -> io::Result<()> {
            let mut worker = Worker(
                Command::new("/bin/sleep")
                    .arg("60")
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
            let (downstream, reader) = UnixStream::pair()?;
            drop(reader);
            let pid = i32::try_from(worker.0.id())
                .ok()
                .and_then(Pid::from_raw)
                .ok_or(io::ErrorKind::InvalidData)?;
            let mut output = worker.0.stdout.take().ok_or(io::ErrorKind::InvalidData)?;
            assert!(matches!(
                collect(
                    &mut worker.0,
                    &mut output,
                    &downstream,
                    Instant::now() + Duration::from_secs(1)
                ),
                Err(Reason::Cancelled)
            ));
            drop(worker);
            assert!(matches!(
                waitpid(Some(pid), WaitOptions::NOHANG),
                Err(Errno::CHILD)
            ));
            Ok(())
        }

        #[test]
        fn expired_deadline_discards_worker_output() -> io::Result<()> {
            let mut worker = Worker(
                Command::new("/bin/sleep")
                    .arg("60")
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
            let (downstream, _reader) = UnixStream::pair()?;
            let mut output = worker.0.stdout.take().ok_or(io::ErrorKind::InvalidData)?;
            assert_eq!(
                collect(&mut worker.0, &mut output, &downstream, Instant::now()),
                Err(Reason::Timeout)
            );
            Ok(())
        }

        #[test]
        fn crash_discards_partial_worker_output() -> io::Result<()> {
            let mut worker = Worker(
                Command::new("/bin/sh")
                    .args(["-c", "ulimit -c 0; printf '{'; kill -SEGV \"$$\""])
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
            let (downstream, _reader) = UnixStream::pair()?;
            let mut output = worker.0.stdout.take().ok_or(io::ErrorKind::InvalidData)?;
            assert_eq!(
                collect(
                    &mut worker.0,
                    &mut output,
                    &downstream,
                    Instant::now() + Duration::from_secs(1)
                ),
                Err(Reason::WorkerFailed)
            );
            Ok(())
        }
    }
}
