// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, Instant},
};

use rustix::{
    fs::{Dir, FileType, Mode, OFlags, ResolveFlags, Stat, fstat, open, openat, openat2, statvfs},
    io::{Errno, Result},
};

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const CONFINED: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_XDEV);
const MAX_DEPTH: usize = 64;
const SCAN_INTERVAL: Duration = Duration::from_secs(5);

pub(super) enum DiskSource {
    DedicatedFilesystem,
    SharedFilesystem,
}

pub(super) struct DiskPeak {
    source: DiskSource,
    last_scan: Option<Instant>,
    peak: Option<u64>,
}

impl DiskPeak {
    pub(super) fn new(source: DiskSource) -> Self {
        Self {
            source,
            last_scan: None,
            peak: None,
        }
    }

    pub(super) fn sample(
        &mut self,
        root: &Path,
        final_sample: bool,
        budget: Duration,
    ) -> Option<u64> {
        let used = match self.source {
            DiskSource::DedicatedFilesystem => statvfs(root).ok().and_then(|stats| {
                stats
                    .f_blocks
                    .checked_sub(stats.f_bfree)?
                    .checked_mul(stats.f_frsize)
            }),
            DiskSource::SharedFilesystem => {
                let now = Instant::now();
                if !final_sample
                    && self
                        .last_scan
                        .is_some_and(|last| now.duration_since(last) < SCAN_INTERVAL)
                {
                    return self.peak;
                }
                self.last_scan = Some(now);
                allocated_bytes(root, now + budget).ok()
            }
        };
        self.peak = self.peak.max(used);
        self.peak
    }
}

// A shared filesystem's statvfs counters describe every tenant. Count only
// this root's allocated blocks, skipping even same-filesystem bind mounts.
fn allocated_bytes(root: &Path, deadline: Instant) -> Result<u64> {
    let root = open(root, DIRECTORY, Mode::empty())?;
    let mut blocks = allocated(&fstat(&root)?)?;
    let mut dirs = vec![Dir::new(root)?];
    let mut hardlinks = HashSet::new();
    while let Some(dir) = dirs.last_mut() {
        if Instant::now() >= deadline {
            return Err(Errno::TIMEDOUT);
        }
        let Some(entry) = dir.read().transpose()? else {
            dirs.pop();
            continue;
        };
        let name = entry.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        let fd = match openat2(
            dir.fd()?,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            CONFINED,
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT | Errno::XDEV) => continue,
            Err(error) => return Err(error),
        };
        let stat = fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode).is_dir() {
            if dirs.len() >= MAX_DEPTH {
                return Err(Errno::OVERFLOW);
            }
            dirs.push(Dir::new(openat(&fd, c".", DIRECTORY, Mode::empty())?)?);
        } else if stat.st_nlink > 1 && !hardlinks.insert(stat.st_ino) {
            continue;
        }
        blocks = blocks
            .checked_add(allocated(&stat)?)
            .ok_or(Errno::OVERFLOW)?;
    }
    blocks.checked_mul(512).ok_or(Errno::OVERFLOW)
}

fn allocated(stat: &Stat) -> Result<u64> {
    u64::try_from(stat.st_blocks).map_err(|_| Errno::OVERFLOW)
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        os::unix::fs::{MetadataExt as _, symlink},
    };

    use super::*;

    #[test]
    fn shared_disk_peak_charges_only_allocated_workspace_blocks() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("root");
        fs::create_dir(&root)?;
        let outside = temp.path().join("unrelated");
        fs::write(&outside, [1; 8192])?;
        let subdirectory = root.join("subdirectory");
        fs::create_dir(&subdirectory)?;
        let data = subdirectory.join("written");
        fs::write(&data, [2; 16 * 1024])?;
        File::open(&data)?.sync_all()?;
        fs::hard_link(&data, root.join("second-link"))?;
        let link = root.join("outside-link");
        symlink(&outside, &link)?;
        let sparse = root.join("sparse");
        File::create(&sparse)?.set_len(1024 * 1024)?;
        let expected_bytes = (fs::metadata(&root)?.blocks()
            + fs::metadata(&subdirectory)?.blocks()
            + fs::metadata(&data)?.blocks()
            + fs::symlink_metadata(&link)?.blocks()
            + fs::metadata(&sparse)?.blocks())
            * 512;

        let budget = Duration::from_secs(1);
        let mut peak = DiskPeak::new(DiskSource::SharedFilesystem);
        assert_eq!(peak.sample(&root, false, Duration::ZERO), None);
        assert_eq!(peak.sample(&root, true, budget), Some(expected_bytes));
        fs::remove_file(&data)?;
        fs::remove_file(root.join("second-link"))?;
        assert_eq!(peak.sample(&root, true, budget), Some(expected_bytes));
        assert_eq!(
            peak.sample(&root, true, Duration::ZERO),
            Some(expected_bytes)
        );
        Ok(())
    }
}
