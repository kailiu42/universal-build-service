//! Filesystem pressure and sparse root disk accounting.

use std::path::Path;

use rustix::{
    fs::{statfs, statvfs},
    io,
};

type Usage = (u64, u64);

struct Sample {
    blocks: Usage,
    fragment_size: u64,
    inodes: Option<Usage>,
}

pub(crate) fn inode_counts(path: &Path, total: u64, available: u64) -> io::Result<Option<Usage>> {
    if total > 0 && available <= total {
        Ok(Some((total, available)))
    } else if total == 0 && available == 0 && statfs(path)?.f_type as u32 == 0x9123_683e {
        // Btrfs allocates inodes dynamically from filesystem space.
        Ok(None)
    } else {
        Err(io::Errno::INVAL)
    }
}

pub(crate) fn exhausted(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(io::Errno::NOSPC.raw_os_error())
}

pub(crate) struct DiskPressure {
    low: u8,
    high: u8,
    paused: bool,
}

impl DiskPressure {
    pub(crate) const fn new(low: u8, high: u8) -> Self {
        Self {
            low,
            high,
            paused: false,
        }
    }

    pub(crate) const fn paused(&self) -> bool {
        self.paused
    }

    /// Sample the build filesystem, returning whether admission changed.
    pub(crate) fn sample(&mut self, path: &Path) -> bool {
        self.sample_stat(path, |path| {
            let stats = statvfs(path)?;
            Ok(Sample {
                blocks: (stats.f_blocks, stats.f_bavail),
                fragment_size: stats.f_frsize,
                inodes: inode_counts(path, stats.f_files, stats.f_favail)?,
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn sample_with(
        &mut self,
        path: &Path,
        read: impl FnOnce(&Path) -> io::Result<(u64, u64, u64, u64, u64)>,
    ) -> bool {
        self.sample_stat(path, |path| {
            let (blocks, available, fragment_size, inodes, available_inodes) = read(path)?;
            Ok(Sample {
                blocks: (blocks, available),
                fragment_size,
                inodes: inode_counts(path, inodes, available_inodes)?,
            })
        })
    }

    /// Both block and inode usage must reach the low watermark before admission resumes.
    fn sample_stat(&mut self, path: &Path, read: impl FnOnce(&Path) -> io::Result<Sample>) -> bool {
        let was_paused = self.paused;
        match read(path) {
            Ok(Sample {
                blocks: (blocks, available_blocks),
                fragment_size,
                inodes,
            }) if blocks > 0 && available_blocks <= blocks && fragment_size > 0 => {
                let available_bytes = available_blocks.saturating_mul(fragment_size);
                metrics::gauge!("ubs_worker_disk_available_bytes").set(available_bytes as f64);

                let used_blocks = u128::from(blocks - available_blocks) * 100;
                let blocks = u128::from(blocks);
                self.paused = if was_paused {
                    let low = u128::from(self.low);
                    used_blocks > blocks * low
                        || inodes.is_some_and(|(total, free)| {
                            u128::from(total - free) * 100 > u128::from(total) * low
                        })
                } else {
                    let high = u128::from(self.high);
                    used_blocks >= blocks * high
                        || inodes.is_some_and(|(total, free)| {
                            u128::from(total - free) * 100 >= u128::from(total) * high
                        })
                };
                if !was_paused && self.paused {
                    tracing::warn!(
                        path = %path.display(),
                        available_bytes,
                        available_inodes = ?inodes.map(|(_, free)| free),
                        high_percent = self.high,
                        "pausing build admission at the disk high watermark"
                    );
                } else if was_paused && !self.paused {
                    tracing::info!(
                        path = %path.display(),
                        available_bytes,
                        available_inodes = ?inodes.map(|(_, free)| free),
                        low_percent = self.low,
                        "resuming build admission at or below the disk low watermark"
                    );
                }
            }
            Ok(sample) => {
                self.paused = true;
                metrics::counter!("ubs_worker_disk_sample_errors_total").increment(1);
                if !was_paused {
                    tracing::warn!(
                        path = %path.display(),
                        blocks = ?sample.blocks,
                        fragment_size = sample.fragment_size,
                        "pausing build admission after an invalid disk sample"
                    );
                }
            }
            Err(error) => {
                self.paused = true;
                metrics::counter!("ubs_worker_disk_sample_errors_total").increment(1);
                if !was_paused {
                    tracing::warn!(
                        path = %path.display(),
                        %error,
                        "pausing build admission after disk sampling failed"
                    );
                }
            }
        }
        metrics::gauge!("ubs_worker_disk_pressure_paused").set(if self.paused { 1.0 } else { 0.0 });
        self.paused != was_paused
    }
}

/// Discount only the sparse root portion of the full disk charge.
pub(super) fn disk_cost(full: u64, root: u64, ratio: u8) -> Option<u64> {
    if ratio == 0 {
        return None;
    }
    full.checked_sub(root)?
        .checked_add(root.div_ceil(u64::from(ratio)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_resource_can_pause_but_both_must_reach_the_low_watermark() {
        let mut pressure = DiskPressure::new(75, 85);
        let path = Path::new("/builds");
        assert!(!pressure.paused());
        // Large counters exercise the widened percentage and byte arithmetic.
        let unit = u64::MAX / 2_000;
        for (available_blocks, available_inodes, changed, paused) in [
            (151, 301, false, false),
            (150, 500, true, true),
            (250, 499, false, true),
            (249, 500, false, true),
            (250, 500, true, false),
            (250, 300, true, true),
            (250, 500, true, false),
        ] {
            assert_eq!(
                pressure.sample_with(path, |_| {
                    Ok((
                        1_000 * unit,
                        available_blocks * unit,
                        4096,
                        2_000 * unit,
                        available_inodes * unit,
                    ))
                }),
                changed
            );
            assert_eq!(pressure.paused(), paused);
        }
    }

    #[test]
    fn invalid_and_failed_samples_pause_until_a_valid_low_sample() {
        let path = Path::new("/builds");
        for invalid in [
            Ok((0, 0, 4096, 100, 100)),
            Ok((100, 101, 4096, 100, 100)),
            Ok((100, 100, 0, 100, 100)),
            Ok((100, 100, 4096, 0, 0)),
            Ok((100, 100, 4096, 100, 101)),
            Err(io::Errno::IO),
        ] {
            let mut pressure = DiskPressure::new(75, 85);
            assert!(pressure.sample_with(path, |_| invalid));
            assert!(pressure.paused());
            assert!(!pressure.sample_with(path, |_| invalid));
            assert!(!pressure.sample_with(path, |_| Ok((100, 25, 4096, 100, 20))));
            assert!(pressure.paused());
            assert!(pressure.sample_with(path, |_| Ok((100, 25, 4096, 100, 25))));
            assert!(!pressure.paused());
        }
    }

    #[test]
    fn dynamic_inodes_follow_space_watermarks() {
        let mut pressure = DiskPressure::new(75, 85);
        for (available, paused) in [(16, false), (15, true), (24, true), (25, false)] {
            pressure.sample_stat(Path::new("/builds"), |_| {
                Ok(Sample {
                    blocks: (100, available),
                    fragment_size: 4096,
                    inodes: None,
                })
            });
            assert_eq!(pressure.paused(), paused);
        }
    }

    #[test]
    fn disk_cost_discounts_only_the_root_and_rounds_up_without_overflow() {
        assert_eq!(disk_cost(109, 101, 1), Some(109));
        assert_eq!(disk_cost(109, 101, 4), Some(34));
        assert_eq!(disk_cost(109, 0, 4), Some(109));
        assert_eq!(disk_cost(109, 110, 1), None);
        assert_eq!(disk_cost(109, 101, 0), None);
        assert_eq!(disk_cost(u64::MAX, u64::MAX, 1), Some(u64::MAX));
        assert_eq!(disk_cost(u64::MAX, u64::MAX, 4), Some(1 << 62));
    }
}
