// SPDX-License-Identifier: Apache-2.0

//! Stacked syscall allowlists for the dedicated diagnostic worker.

use super::{Reason, Result};

pub(super) fn prepare() -> Result<()> {
    use capctl::{CapState, caps::ambient};
    use rustix::process::{geteuid, getuid};

    if getuid().is_root() || geteuid().is_root() {
        return Err(Reason::Isolation);
    }
    let caps = CapState::get_current().map_err(|_| Reason::Isolation)?;
    if !caps.effective.is_empty() || !caps.permitted.is_empty() || !caps.inheritable.is_empty() {
        return Err(Reason::Isolation);
    }
    // Also clear ambient capabilities not known to the library.
    ambient::clear().map_err(|_| Reason::Isolation)?;
    install(Phase::Pin)
}

pub(super) fn restrict() -> Result<()> {
    install(Phase::Compare)
}

#[derive(Clone, Copy)]
enum Phase {
    Pin,
    Compare,
}

#[cfg(all(
    target_endian = "little",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
fn install(phase: Phase) -> Result<()> {
    use std::collections::BTreeMap;

    use rustix::fs::OFlags;
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule,
    };

    fn filter(phase: Phase) -> seccompiler::Result<BpfProgram> {
        let eq = |index, value| {
            SeccompCondition::new(index, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value)
        };
        let masked_eq = |index, mask, value| {
            SeccompCondition::new(
                index,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::MaskedEq(mask),
                value,
            )
        };
        let input_fd = || SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ge, 3);
        let mut calls: BTreeMap<_, _> = [
            libc::SYS_brk,
            libc::SYS_munmap,
            libc::SYS_mremap,
            libc::SYS_madvise,
            libc::SYS_getrandom,
            libc::SYS_rt_sigreturn,
            libc::SYS_futex,
            libc::SYS_exit,
            libc::SYS_exit_group,
        ]
        .into_iter()
        .map(|call| (call, Vec::new()))
        .collect();

        // Only input descriptors issued during pinning (never stdio) can be
        // read. The report goes to the supervisor's pipe on stdout.
        for call in [
            libc::SYS_read,
            libc::SYS_readv,
            libc::SYS_pread64,
            libc::SYS_fstat,
            libc::SYS_lseek,
            libc::SYS_close,
        ] {
            calls.insert(call, vec![SeccompRule::new(vec![input_fd()?])?]);
        }
        for call in [libc::SYS_write, libc::SYS_writev] {
            calls.insert(
                call,
                vec![SeccompRule::new(vec![eq(0, libc::STDOUT_FILENO as u64)?])?],
            );
        }
        // Debug builds check fd ownership before close.
        let mut fcntl = vec![SeccompRule::new(vec![
            input_fd()?,
            eq(1, libc::F_GETFD as u64)?,
        ])?];
        if matches!(phase, Phase::Pin) {
            fcntl.push(SeccompRule::new(vec![
                input_fd()?,
                eq(1, libc::F_GETFL as u64)?,
            ])?);
            let open_flags = OFlags::CLOEXEC
                | OFlags::DIRECTORY
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::PATH
                | OFlags::LARGEFILE;
            calls.insert(
                libc::SYS_openat,
                vec![SeccompRule::new(vec![masked_eq(
                    2,
                    u64::from(!open_flags.bits() | OFlags::CLOEXEC.bits()),
                    u64::from(OFlags::CLOEXEC.bits()),
                )?])?],
            );
            calls.insert(
                libc::SYS_getdents64,
                vec![SeccompRule::new(vec![input_fd()?])?],
            );
            // Stack the comparison filter. No other prctl or seccomp mode is
            // needed, and adding a filter cannot widen the initial allowlist.
            calls.insert(
                libc::SYS_prctl,
                vec![SeccompRule::new(vec![
                    eq(0, libc::PR_SET_NO_NEW_PRIVS as u64)?,
                    eq(1, 1)?,
                    eq(2, 0)?,
                    eq(3, 0)?,
                    eq(4, 0)?,
                ])?],
            );
            calls.insert(
                libc::SYS_seccomp,
                vec![SeccompRule::new(vec![
                    eq(0, libc::SECCOMP_SET_MODE_FILTER as u64)?,
                    eq(1, libc::SECCOMP_FILTER_FLAG_TSYNC)?,
                ])?],
            );
        }
        calls.insert(libc::SYS_fcntl, fcntl);
        calls.insert(
            libc::SYS_mmap,
            vec![SeccompRule::new(vec![
                masked_eq(2, libc::PROT_EXEC as u64, 0)?,
                masked_eq(3, libc::MAP_ANONYMOUS as u64, libc::MAP_ANONYMOUS as u64)?,
            ])?],
        );
        calls.insert(
            libc::SYS_mprotect,
            vec![SeccompRule::new(vec![masked_eq(
                2,
                libc::PROT_EXEC as u64,
                0,
            )?])?],
        );
        SeccompFilter::new(
            calls,
            SeccompAction::KillProcess,
            SeccompAction::Allow,
            std::env::consts::ARCH.try_into()?,
        )?
        .try_into()
        .map_err(Into::into)
    }

    let filter = filter(phase).map_err(|_| Reason::Isolation)?;
    seccompiler::apply_filter_all_threads(&filter).map_err(|_| Reason::Isolation)
}

#[cfg(not(all(
    target_endian = "little",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
)))]
fn install(_: Phase) -> Result<()> {
    Err(Reason::Isolation)
}
